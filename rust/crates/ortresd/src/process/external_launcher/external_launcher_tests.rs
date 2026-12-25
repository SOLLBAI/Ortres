//! The cases of `apps/server/src/process/externalLauncher.test.ts` that look editors up on disk.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;

#[cfg(unix)]
use super::super::is_usable_file_manager_command::tests::at;
use super::super::is_usable_file_manager_command::tests::{
    file_services, input, services, succeed,
};
use super::tests::commands;
#[cfg(windows)]
use super::tests::{decode, reveal};
use super::*;
use crate::stale_while_revalidate::tests::ManualClock;

const WINDOWS_EXTENSIONS: &str = ".COM;.EXE;.BAT;.CMD";

/// `path.join(root, relative)`.
fn join(root: &Path, relative: &str) -> String {
    let mut path = root.to_path_buf();
    path.extend(relative.split('/').filter(|part| !part.is_empty()));
    path.to_str().unwrap().to_string()
}

fn write_mode(root: &Path, relative: &str, content: &str, mode: u32) -> String {
    let path = join(root, relative);
    std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
    if mode == 0o755 {
        crate::test_program::write_program(&path, content);
        return path;
    }
    std::fs::write(&path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = mode;
    path
}

fn write_script(root: &Path, relative: &str) -> String {
    write_mode(root, relative, "#!/bin/sh\n", 0o755)
}

async fn editors_on(platform: &str, entries: &[(&str, &str)]) -> Vec<String> {
    let (services, _) = file_services(platform, entries, succeed());
    make(Arc::new(services))
        .resolve_available_editors()
        .await
        .unwrap()
}

fn offers(editors: &[String], id: &str) -> bool {
    editors.iter().any(|editor| editor == id)
}

/// Discovers `editor`, launches it, and returns the last command started.
async fn discover_and_launch(
    platform: &str,
    entries: &[(&str, &str)],
    request: LaunchEditorInput,
) -> StandardCommand {
    let (services, spawner) = file_services(platform, entries, succeed());
    let launcher = make(Arc::new(services));
    let editors = launcher.resolve_available_editors().await.unwrap();
    assert!(offers(&editors, &request.editor), "{editors:?}");
    launcher.launch_editor(&request).await.unwrap();
    commands(&spawner).pop().unwrap()
}

// TS: "discovers and launches $editor from a versioned macOS bundle"
#[tokio::test]
async fn discovers_and_launches_from_a_versioned_macos_bundle() {
    for (editor, install) in [
        (
            "webstorm",
            "Applications/WebStorm 2026.2.app/Contents/MacOS/webstorm",
        ),
        (
            "idea",
            "Applications/IntelliJ IDEA 2026.1.4.app/Contents/MacOS/idea",
        ),
    ] {
        let home = TempDir::new().unwrap();
        let executable = write_script(home.path(), install);
        let spawned = discover_and_launch(
            "darwin",
            &[
                ("HOME", &join(home.path(), "")),
                ("PATH", &join(home.path(), "empty")),
            ],
            LaunchEditorInput {
                project_root: Some("/workspace with spaces".to_string()),
                ..input(editor, "/workspace with spaces/file.ts:12:4")
            },
        )
        .await;
        assert_eq!(spawned.command, executable);
        assert_eq!(
            spawned.args,
            [
                "/workspace with spaces",
                "--line",
                "12",
                "--column",
                "3",
                "/workspace with spaces/file.ts",
            ]
        );
    }
}

// TS: "matches macOS bundles on the name boundary only"
#[tokio::test]
async fn matches_macos_bundles_on_the_name_boundary_only() {
    for (bundle, offered) in [("WebStormHelper.app", false), ("WebStorm.app", true)] {
        let home = TempDir::new().unwrap();
        write_script(
            home.path(),
            &format!("Applications/{bundle}/Contents/MacOS/webstorm"),
        );
        let editors = editors_on(
            "darwin",
            &[
                ("HOME", &join(home.path(), "")),
                ("PATH", &join(home.path(), "bin")),
            ],
        )
        .await;
        assert_eq!(offers(&editors, "webstorm"), offered);
    }
}

// TS: "keeps the macOS VS Code Insiders bundle out of stable VS Code"
#[tokio::test]
async fn keeps_the_insiders_bundle_out_of_stable_vs_code() {
    let home = TempDir::new().unwrap();
    // The real Insiders bundle ships both `code-insiders` and `code`.
    let bin = "Applications/Visual Studio Code - Insiders.app/Contents/Resources/app/bin";
    write_script(home.path(), &format!("{bin}/code"));
    let insiders = write_script(home.path(), &format!("{bin}/code-insiders"));
    let root = join(home.path(), "");
    let empty = join(home.path(), "empty");
    let entries = [("HOME", root.as_str()), ("PATH", empty.as_str())];
    let (mut services, _) = file_services("darwin", &entries, succeed());
    // A stable VS Code installed on the test host must not answer for this home.
    let missing = join(home.path(), "missing");
    services.commands.system_directory = Box::new(move |_| missing.clone());
    let editors = make(Arc::new(services))
        .resolve_available_editors()
        .await
        .unwrap();
    assert!(!offers(&editors, "vscode"));
    let spawned = discover_and_launch(
        "darwin",
        &entries,
        input("vscode-insiders", "/workspace/file.ts"),
    )
    .await;
    assert_eq!(spawned.command, insiders);
}

// TS: "discovers a numbered JetBrains Toolbox script on $platform"
#[tokio::test]
async fn discovers_a_numbered_jet_brains_toolbox_script() {
    for (platform, scripts, suffix, install) in [
        (
            "darwin",
            "Library/Application Support/JetBrains/Toolbox/scripts",
            "",
            None,
        ),
        ("linux", ".local/share/JetBrains/Toolbox/scripts", "", None),
        ("win32", "JetBrains/Toolbox/scripts", ".cmd", None),
        (
            "win32",
            "JetBrains/Toolbox/scripts",
            ".cmd",
            Some("Programs/IntelliJ IDEA/bin/idea64.exe"),
        ),
    ] {
        let home = TempDir::new().unwrap();
        write_script(home.path(), &format!("{scripts}/idea10{suffix}"));
        let second = write_script(home.path(), &format!("{scripts}/idea2{suffix}"));
        let expected = install.map_or(second, |install| {
            write_mode(home.path(), install, "", 0o755)
        });
        let root = join(home.path(), "");
        let (mut services, spawner) = file_services(
            platform,
            &[
                ("HOME", &root),
                ("LOCALAPPDATA", &root),
                ("PATH", &join(home.path(), "empty")),
                ("PATHEXT", WINDOWS_EXTENSIONS),
            ],
            succeed(),
        );
        let missing = join(home.path(), "missing");
        services.commands.system_directory = Box::new(move |_| missing.clone());
        // Report the resolved file itself instead of a shim's command line.
        services.resolve_executable = Box::new(|command, _, _| Some(format!("{command}.resolved")));
        make(Arc::new(services))
            .launch_editor(&input("idea", "/workspace"))
            .await
            .unwrap();
        let spawned = commands(&spawner).pop().unwrap();
        assert_eq!(
            spawned.command.trim_end_matches(".resolved"),
            expected,
            "{platform}"
        );
        assert_eq!(spawned.args, ["/workspace"]);
    }
}

// TS: "does not report the agy CLI as the Antigravity IDE on ${platform}"
#[tokio::test]
async fn does_not_report_the_agy_cli_as_the_antigravity_ide() {
    for (platform, install, on_path) in [
        ("darwin", ".local/bin/agy", true),
        ("linux", ".local/bin/agy", false),
        ("win32", "agy/bin/agy.cmd", true),
    ] {
        if cfg!(windows) && platform != "win32" {
            continue;
        }
        let home = TempDir::new().unwrap();
        let executable = write_script(home.path(), install);
        let root = join(home.path(), "");
        let path = if on_path {
            Path::new(&executable)
                .parent()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        } else {
            join(home.path(), "empty")
        };
        let editors = editors_on(
            platform,
            &[
                ("HOME", &root),
                ("LOCALAPPDATA", &root),
                ("PATH", &path),
                ("PATHEXT", WINDOWS_EXTENSIONS),
            ],
        )
        .await;
        assert!(!offers(&editors, "antigravity"), "{platform}");
    }
}

// TS: "memoizes editor discovery and refreshes in the background after the cache window"
#[tokio::test]
async fn memoizes_editor_discovery_and_refreshes_after_the_cache_window() {
    let (mut services, _) = services("win32", &[], &[], succeed());
    let lookups = Arc::new(AtomicUsize::new(0));
    let looked_up = Arc::new(tokio::sync::Notify::new());
    let (count, notify) = (Arc::clone(&lookups), Arc::clone(&looked_up));
    services.commands.is_command_available = Box::new(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        notify.notify_one();
        true
    });
    let clock = ManualClock::new();
    let launcher = make_on(Arc::new(services), Arc::new(clock.clone()));

    let first = launcher.resolve_available_editors().await.unwrap();
    assert!(offers(&first, "vscode"));
    let after_first_scan = lookups.load(Ordering::SeqCst);
    assert!(after_first_scan > 0);
    // Take the first scan's permit so the wait below sees only the rescan.
    looked_up.notified().await;

    // Past the shared command-resolution cache TTL (30s) but within the discovery cache window.
    clock.advance(Duration::from_secs(31));
    assert_eq!(launcher.resolve_available_editors().await.unwrap(), first);
    assert_eq!(lookups.load(Ordering::SeqCst), after_first_scan);

    // Past the window the next call still answers from the memoized set and rescans behind it.
    clock.advance(Duration::from_secs(30));
    assert_eq!(launcher.resolve_available_editors().await.unwrap(), first);
    looked_up.notified().await;
    assert!(lookups.load(Ordering::SeqCst) > after_first_scan);
}

// TS: "launches stable Zed on Windows when %s comes first on PATH"
#[tokio::test]
async fn launches_stable_zed_when_a_prerelease_comes_first_on_path() {
    for channel in ["Zed Nightly", "Zed Preview"] {
        let root = TempDir::new().unwrap();
        // A user folder naming Zed and a channel does not mark either install.
        let programs = "Users/zedpreview/Programs";
        write_mode(
            root.path(),
            &format!("{programs}/{channel}/bin/zed.EXE"),
            "",
            0o755,
        );
        let stable = write_mode(
            root.path(),
            &format!("{programs}/Zed/bin/zed.EXE"),
            "",
            0o755,
        );
        let prerelease_bin = join(root.path(), &format!("{programs}/{channel}/bin"));
        let stable_bin = join(root.path(), &format!("{programs}/Zed/bin"));
        let launch = async |path: String| {
            let (services, spawner) = file_services(
                "win32",
                &[("PATH", &path), ("PATHEXT", WINDOWS_EXTENSIONS)],
                succeed(),
            );
            make(Arc::new(services))
                .launch_editor(&input("zed", "C:\\workspace"))
                .await
                .unwrap();
            commands(&spawner).pop().unwrap()
        };
        let spawned = launch(format!("{prerelease_bin};{stable_bin}")).await;
        assert_eq!(spawned.command, stable);
        assert_eq!(spawned.args, ["C:\\workspace"]);
        assert_eq!(
            launch(format!("{stable_bin};{prerelease_bin}"))
                .await
                .command,
            "zed"
        );
        // With only the prerelease install left, it still opens by name.
        std::fs::remove_file(&stable).unwrap();
        assert_eq!(
            launch(format!("{prerelease_bin};{stable_bin}"))
                .await
                .command,
            "zed"
        );
    }
}

/// A server on this machine finds its own commands and starts them.
#[tokio::test]
async fn the_live_services_read_this_host() {
    let services = Services::live();
    let env = read_command_lookup_env(&services.config_env);
    let command = if cfg!(windows) { "cmd" } else { "sh" };
    assert!(services.is_command_available(command, &env));
    assert!(!services.is_command_available("ortres-no-such-command", &env));
    assert!((services.exists)(&services.home_directory).unwrap());
    assert!((services.is_directory)(&services.home_directory));
}

#[cfg(windows)]
mod windows {
    use super::super::super::is_usable_file_manager_command::tests::env;
    use super::*;

    /// Runs the PowerShell source of `command` behind `stubs` and returns what it prints.
    async fn run_with_stubs(command: &StandardCommand, stubs: &str) -> String {
        let source = format!("{stubs}{}", decode(command));
        let mut args = command.args.clone();
        *args.last_mut().unwrap() = encode_utf16_le_base64(&source);
        let command = StandardCommand {
            args,
            ..StandardCommand::new(&command.command, &[])
        };
        let (stdout, _) = NodeChildProcessSpawner.output(command).await.unwrap();
        stdout.trim().to_string()
    }

    async fn launch(request: LaunchEditorInput) -> StandardCommand {
        let target = request.cwd.clone();
        let (mut services, spawner) = file_services("win32", &[], succeed());
        services.config_env = env(&[("PATH", "C:\\Windows"), ("PATHEXT", ".EXE")]);
        services.exists = Box::new(move |path| Ok(path == target));
        make(Arc::new(services))
            .launch_editor(&request)
            .await
            .unwrap();
        commands(&spawner).pop().unwrap()
    }

    // TS: "opens Windows folders through the default shell handler"
    #[tokio::test]
    async fn power_shell_opens_the_folder_named_by_the_literal() {
        let spawned = launch(input(
            "file-manager",
            "C:/workspace [draft]/author's ‘left’ ‚low‛ $media/’; Write-Output injected; #",
        ))
        .await;
        assert_eq!(spawned.options.detached, Some(false));
        let printed = run_with_stubs(
            &spawned,
            "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); function Invoke-Item { param($LiteralPath) Write-Output $LiteralPath }; ",
        )
        .await;
        assert_eq!(
            printed,
            "C:\\workspace [draft]\\author's ‘left’ ‚low‛ $media\\’; Write-Output injected; #"
        );
    }

    // TS: "reveals ${target} with ${replacement}/${verb} handled by ${handler}"
    #[tokio::test]
    async fn power_shell_reveals_through_the_registered_handler() {
        let file = "C:/repo/file.txt";
        let selected = "explorer.exe /select,\"C:\\repo\\file.txt\"";
        for (replacement, verb, handler, target, expected) in [
            ("none", "none", "", file, selected),
            (
                "Directory",
                "openindopus",
                "dopusrt.exe",
                file,
                "shell:C:\\repo",
            ),
            (
                "Folder",
                "openindopus",
                "dopusrt.exe",
                file,
                "shell:C:\\repo",
            ),
            (
                "Folder",
                "open",
                "\"C:\\Windows\\explorer.exe\"",
                file,
                selected,
            ),
            ("Folder", "open", "ExplorerDelegate", file, selected),
            ("Drive", "openindopus", "dopusrt.exe", file, selected),
            (
                "Drive",
                "openindopus",
                "dopusrt.exe",
                "C:/file.txt",
                "shell:C:\\",
            ),
        ] {
            let spawned = launch(reveal(target)).await;
            let stubs = format!(
                r#"function Get-ItemProperty {{ param($LiteralPath, $ErrorAction) @{{ '(default)' = if ($LiteralPath -eq 'Registry::HKEY_CLASSES_ROOT\{replacement}\shell') {{ '{verb}' }} elseif ($LiteralPath -eq 'Registry::HKEY_CLASSES_ROOT\{replacement}\shell\{verb}\command') {{ '{handler}' }} else {{ 'none' }}; DelegateExecute = if ('{handler}' -eq 'ExplorerDelegate') {{ '{{11dbb47c-a525-400b-9e80-a54615a090c0}}' }} else {{ '' }} }} }}; function Invoke-Item {{ param($LiteralPath) Write-Output "shell:$LiteralPath" }}; function Start-Process {{ param($FilePath, $ArgumentList) Write-Output "$FilePath $ArgumentList" }}; "#
            );
            assert_eq!(
                run_with_stubs(&spawned, &stubs).await,
                expected,
                "{replacement}/{verb} {handler}"
            );
        }
    }
}

// Windows drive letters break POSIX PATH splitting, and these cases need /bin/sh stubs.
#[cfg(unix)]
mod posix {
    use super::super::super::is_usable_file_manager_command::Services;
    use super::*;

    // TS: "opens ${cwd} with the macOS Zed bundle when another zed is on PATH"
    #[tokio::test]
    async fn opens_with_the_macos_zed_bundle_when_another_zed_is_on_path() {
        for cwd in [
            "/workspace with spaces/",
            "/workspace with spaces/file.ts:12:4",
        ] {
            let home = TempDir::new().unwrap();
            let executable = write_script(home.path(), "Applications/Zed.app/Contents/MacOS/cli");
            write_script(home.path(), "zfs/bin/zed");
            let spawned = discover_and_launch(
                "darwin",
                &[
                    ("HOME", &join(home.path(), "")),
                    ("PATH", &join(home.path(), "zfs/bin")),
                ],
                input("zed", cwd),
            )
            .await;
            assert_eq!(spawned.command, executable);
            assert_eq!(spawned.args, [cwd]);
            assert_eq!(spawned.options.shell, Some(false));
        }
    }

    /// Services whose `--version` checks run for real and whose launches are recorded; system
    /// directories point into `home`, so an editor installed on the host cannot answer.
    fn probing(
        platform: &str,
        home: &TempDir,
        path: &str,
    ) -> (
        Services,
        Arc<super::super::super::is_usable_file_manager_command::tests::FakeSpawner>,
    ) {
        let (mut services, spawner) = file_services(
            platform,
            &[
                ("HOME", &join(home.path(), "")),
                ("PATH", path),
                ("DISPLAY", ":0"),
            ],
            succeed(),
        );
        services.commands.probe_version = Services::live().commands.probe_version;
        let system_bin = join(home.path(), "system-bin");
        services.commands.system_directory = Box::new(move |_| system_bin.clone());
        (services, spawner)
    }

    /// What `resolveEditorCommand` finds: the launched command, or `None`.
    async fn resolved(platform: &str, home: &TempDir, path: &str, editor: &str) -> Option<String> {
        let (services, spawner) = probing(platform, home, path);
        let launched = make(Arc::new(services))
            .launch_editor(&input(editor, "/workspace"))
            .await;
        let command = commands(&spawner).pop().map(|command| command.command);
        assert_eq!(launched.is_ok(), command.is_some());
        command
    }

    // TS: the `--version` table ("${title} on ${platform}")
    #[tokio::test]
    async fn checks_that_a_command_on_path_is_the_editor() {
        for (id, first, extra, on_darwin, on_linux) in [
            ("cursor", "", "bundle", "cursor", "cursor"),
            ("cursor", "exec sleep 30", "none", "cursor", "cursor"),
            ("cursor", "exit 1", "later", "later", "later"),
            ("cursor", "exit 1", "bundle", "bundle", "none"),
            ("zed", "exec sleep 30", "none", "none", "none"),
        ] {
            for (platform, expected) in [("darwin", on_darwin), ("linux", on_linux)] {
                let home = TempDir::new().unwrap();
                write_mode(
                    home.path(),
                    &format!("bin/{id}"),
                    &format!("#!/bin/sh\n{first}\n"),
                    0o755,
                );
                let later = format!("later-bin/{id}");
                let bundle = "Applications/Cursor.app/Contents/Resources/app/bin/cursor";
                match extra {
                    "later" => drop(write_script(home.path(), &later)),
                    "bundle" => drop(write_script(home.path(), bundle)),
                    _ => {}
                }
                let path = format!(
                    "{}:{}",
                    join(home.path(), "bin"),
                    join(home.path(), "later-bin")
                );
                assert_eq!(
                    resolved(platform, &home, &path, id).await,
                    match expected {
                        "none" => None,
                        "later" => Some(join(home.path(), &later)),
                        "bundle" => Some(join(home.path(), bundle)),
                        name => Some(name.to_string()),
                    },
                    "{id} {first} {extra} {platform}"
                );
            }
        }
    }

    // TS: "prefers the Zed editor on Linux with ${layout}"
    #[tokio::test]
    async fn prefers_the_zed_editor_on_linux() {
        for (on_path, fallback, expected_fallback) in [
            (vec!["zed", "zeditor"], vec![], false),
            (vec!["zed"], vec!["zeditor"], true),
            (vec![], vec!["zed", "zeditor"], true),
        ] {
            let home = TempDir::new().unwrap();
            for name in on_path {
                write_script(home.path(), &format!("bin/{name}"));
            }
            for name in fallback {
                write_script(home.path(), &format!(".local/bin/{name}"));
            }
            let spawned = discover_and_launch(
                "linux",
                &[
                    ("HOME", &join(home.path(), "")),
                    ("PATH", &join(home.path(), "bin")),
                    ("DISPLAY", ":0"),
                ],
                input("zed", "/workspace"),
            )
            .await;
            let expected = if expected_fallback {
                join(home.path(), ".local/bin/zeditor")
            } else {
                "zeditor".to_string()
            };
            assert_eq!(spawned.command, expected);
            assert_eq!(spawned.args, ["/workspace"]);
        }
    }

    const ZED: &str = "#!/bin/sh\necho 'Zed 0.200.0'\n";

    // TS: "prefers zeditor in a later Linux fallback directory"
    #[tokio::test]
    async fn prefers_zeditor_in_a_later_fallback_directory() {
        let home = TempDir::new().unwrap();
        let zed = write_mode(home.path(), ".local/bin/zed", ZED, 0o755);
        let zeditor = write_mode(home.path(), "system-bin/zeditor", ZED, 0o755);
        assert_eq!(
            resolved("linux", &home, "", "zed").await,
            Some(zeditor.clone())
        );
        std::fs::remove_file(zeditor).unwrap();
        assert_eq!(resolved("linux", &home, "", "zed").await, Some(zed));
    }

    // TS: "does not offer the OpenZFS zed daemon as Zed on Linux"
    #[tokio::test]
    async fn does_not_offer_the_open_zfs_zed_daemon_as_zed() {
        let home = TempDir::new().unwrap();
        // OpenZFS zed only takes short options: `--version` is rejected with usage on stderr.
        write_mode(
            home.path(),
            "bin/zed",
            "#!/bin/sh\necho \"Invalid option '--'\" >&2\necho 'Usage: zed [OPTION]...' >&2\nexit 1\n",
            0o755,
        );
        let path = format!(
            "{}:{}",
            join(home.path(), "bin"),
            join(home.path(), "later-bin")
        );
        assert_eq!(resolved("linux", &home, &path, "zed").await, None);
        assert_eq!(resolved("darwin", &home, &path, "zed").await, None);

        let editor = write_mode(home.path(), ".local/bin/zed", ZED, 0o755);
        assert_eq!(
            resolved("linux", &home, &path, "zed").await,
            Some(editor.clone())
        );
        std::fs::remove_file(editor).unwrap();
        let later = write_mode(home.path(), "later-bin/zed", ZED, 0o755);
        for platform in ["linux", "darwin"] {
            assert_eq!(
                resolved(platform, &home, &path, "zed").await,
                Some(later.clone())
            );
        }
    }

    // TS: "does not open Zed with the OpenZFS zed daemon on Linux"
    #[tokio::test]
    async fn does_not_open_zed_with_the_open_zfs_zed_daemon() {
        let home = TempDir::new().unwrap();
        write_mode(home.path(), "bin/zed", "#!/bin/sh\nexit 1\n", 0o755);
        let (mut services, spawner) = file_services(
            "linux",
            &[
                ("HOME", &join(home.path(), "")),
                ("PATH", &join(home.path(), "bin")),
                ("DISPLAY", ":0"),
            ],
            Box::new(|command| {
                let code = i64::from(command.args.first().is_some_and(|arg| arg == "--version"));
                Ok((String::new(), code))
            }),
        );
        let system_bin = join(home.path(), "system-bin");
        services.commands.system_directory = Box::new(move |_| system_bin.clone());
        let error = make(Arc::new(services))
            .launch_editor(&input("zed", "/workspace"))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ExternalLauncherError::CommandNotFound { .. }
        ));
        let args: Vec<_> = commands(&spawner)
            .into_iter()
            .map(|command| command.args)
            .collect();
        assert_eq!(args, [["--version"]]);
    }

    // TS: "ignores unusable app bundles and keeps PATH launchers first"
    #[tokio::test]
    async fn ignores_unusable_app_bundles_and_keeps_path_launchers_first() {
        let home = TempDir::new().unwrap();
        let bundle = "Applications/Cursor.app/Contents/Resources/app/bin/code";
        let root = join(home.path(), "");
        let bin = join(home.path(), "bin");
        let entries = [("HOME", root.as_str()), ("PATH", bin.as_str())];
        let before = editors_on("darwin", &entries).await;
        let executable = join(home.path(), bundle);
        std::fs::create_dir_all(&executable).unwrap();
        assert_eq!(editors_on("darwin", &entries).await, before);
        std::fs::remove_dir_all(&executable).unwrap();
        write_mode(home.path(), bundle, "#!/bin/sh\n", 0o644);
        assert_eq!(editors_on("darwin", &entries).await, before);
        write_mode(home.path(), bundle, "#!/bin/sh\n", 0o755);
        write_script(home.path(), "bin/cursor");
        let (services, spawner) = file_services(
            "darwin",
            &[("HOME", &root), ("PATH", &format!("{bin}:/usr/bin"))],
            succeed(),
        );
        make(Arc::new(services))
            .launch_editor(&input("cursor", "/workspace"))
            .await
            .unwrap();
        assert_eq!(commands(&spawner).pop().unwrap().command, "cursor");
    }

    // TS: "opens a project folder in a new VS Code window and a file in the existing one"
    #[tokio::test]
    async fn opens_real_folders_and_files_in_the_right_window() {
        let home = TempDir::new().unwrap();
        for name in ["code", "zeditor", "idea"] {
            write_script(home.path(), &format!("bin/{name}"));
        }
        let project = join(home.path(), "project");
        let colon_project = join(home.path(), "project/build:2026");
        std::fs::create_dir_all(&colon_project).unwrap();
        let file = format!("{project}/file.ts:3:7");
        let exact = write_mode(home.path(), "project/a:12", "exact", 0o644);
        std::fs::create_dir_all(format!("{exact}:1:1")).unwrap();
        let positioned = write_mode(home.path(), "project/position.txt", "position", 0o644);
        std::fs::write(format!("{positioned}:7"), "collision").unwrap();
        let exponent = format!("{project}/exponent:1e3");
        let (services, spawner) = file_services(
            "linux",
            &[("PATH", &join(home.path(), "bin")), ("DISPLAY", ":0")],
            succeed(),
        );
        let launcher = make(Arc::new(services));
        for (editor, cwd, position) in [
            ("vscode", &project, None),
            ("vscode", &file, None),
            ("vscode", &colon_project, None),
            ("vscode", &exact, at(None, None)),
            ("vscode", &exact, at(Some(5), None)),
            ("zed", &exact, at(None, None)),
            ("zed", &positioned, at(Some(5), Some(3))),
            ("zed", &positioned, at(Some(7), None)),
            ("vscode", &exponent, at(Some(5), None)),
            ("idea", &exact, at(Some(5), Some(3))),
        ] {
            launcher
                .launch_editor(&LaunchEditorInput {
                    position,
                    ..input(editor, cwd)
                })
                .await
                .unwrap();
        }
        let args: Vec<_> = commands(&spawner)
            .into_iter()
            .map(|command| command.args)
            .collect();
        assert_eq!(
            args,
            [
                vec!["--new-window".to_string(), project],
                vec!["--goto".to_string(), file],
                vec!["--new-window".to_string(), colon_project],
                vec![exact.clone()],
                vec![exact.clone()],
                vec![exact.clone()],
                vec![format!("{positioned}:5:3")],
                vec![positioned],
                vec![exponent],
                ["--line", "5", "--column", "2", exact.as_str()]
                    .map(str::to_string)
                    .to_vec(),
            ]
        );
    }
}
