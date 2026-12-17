use crate::cli_args::{is_js_space, tokenize_cli_args};

pub const ORTRES_CODEX_LAUNCH_ARGS_ENV: &str = "ORTRES_CODEX_LAUNCH_ARGS";

pub const SHARED_VALUE_FLAGS: &[&str] = &["--config", "-c", "--enable", "--disable"];
pub const SHARED_INLINE_PREFIXES: &[&str] = &["--config=", "-c=", "--enable=", "--disable="];

fn trim_js(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

/// `resolveCodexLaunchArgs(launchArgs, environment)`. `env_override` is the value of
/// `ORTRES_CODEX_LAUNCH_ARGS` (the caller reads it; this function does not touch the environment).
pub fn resolve_codex_launch_args(launch_args: Option<&str>, env_override: Option<&str>) -> String {
    if let Some(override_value) = env_override
        && !trim_js(override_value).is_empty()
    {
        return override_value.to_owned();
    }
    launch_args.map(trim_js).unwrap_or("").to_owned()
}

/// `codexAppServerArgs`.
pub fn codex_app_server_args(launch_args: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "app-server".to_owned(),
        "-c".to_owned(),
        "thread_unload_delay_secs=0".to_owned(),
    ];
    args.extend(tokenize_cli_args(launch_args));
    args
}

struct LaunchArgFilter {
    switches: &'static [&'static str],
    value_flags: &'static [&'static str],
    inline_prefixes: &'static [&'static str],
}

const MCP_LIST_FILTER: LaunchArgFilter = LaunchArgFilter {
    switches: &[],
    value_flags: &["--config", "-c", "--enable", "--disable", "--profile", "-p"],
    inline_prefixes: &[
        "--config=",
        "-c=",
        "--enable=",
        "--disable=",
        "--profile=",
        "-p=",
    ],
};

// `codex exec` also takes the local model provider flags; `codex mcp list` rejects them.
const EXEC_FILTER: LaunchArgFilter = LaunchArgFilter {
    switches: &["--strict-config", "--oss"],
    value_flags: &[
        "--config",
        "-c",
        "--enable",
        "--disable",
        "--local-provider",
        "--profile",
        "-p",
    ],
    inline_prefixes: &[
        "--config=",
        "-c=",
        "--enable=",
        "--disable=",
        "--local-provider=",
        "--profile=",
        "-p=",
    ],
};

fn normalize_arg(raw: &str) -> String {
    let prefix = raw.get(..2).unwrap_or("");
    if (prefix == "-c" || prefix == "-p")
        && let Some(rest) = raw.get(2..)
        && let Some(third) = rest.chars().next()
        && third != '='
    {
        let tail = rest.get(third.len_utf8()..).unwrap_or("");
        return format!("{prefix}={third}{tail}");
    }
    raw.to_owned()
}

fn filter_launch_args(launch_args: Option<&str>, allowed: &LaunchArgFilter) -> Vec<String> {
    let args = tokenize_cli_args(launch_args);
    let mut kept = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let Some(raw_arg) = args.get(index) else {
            break;
        };
        let arg = normalize_arg(raw_arg);

        if allowed.switches.contains(&arg.as_str()) {
            kept.push(arg);
        } else if allowed.value_flags.contains(&arg.as_str()) {
            let value = args.get(index + 1);
            if value.is_some_and(|raw| !raw.starts_with('-')) {
                kept.push(arg);
                if let Some(value) = value {
                    kept.push(value.clone());
                }
                index += 1;
            }
        } else if allowed
            .inline_prefixes
            .iter()
            .any(|prefix| arg.starts_with(prefix))
        {
            kept.push(arg);
        }
        index += 1;
    }
    kept
}

const MCP_LIST_DISABLED_FEATURES: &[&str] = &["apps", "connectors", "plugins"];
const EXEC_DISABLED_FEATURES: &[&str] = &["apps", "connectors", "plugins", "hooks", "codex_hooks"];

// Codex can apply explicit --enable flags after trailing -c overrides.
fn omit_feature_enables(args: &[String], features: &[&str]) -> Vec<String> {
    let mut kept = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        if let Some(feature) = arg.strip_prefix("--enable=") {
            if !features.contains(&feature) {
                kept.push(arg.clone());
            }
            continue;
        }
        if arg == "--enable" {
            let next = args.get(index + 1).map_or("", String::as_str);
            if !features.contains(&next) {
                kept.push(arg.clone());
            }
            continue;
        }
        let follows_enable = index > 0
            && args
                .get(index - 1)
                .is_some_and(|previous| previous == "--enable");
        if !(follows_enable && features.contains(&arg.as_str())) {
            kept.push(arg.clone());
        }
    }
    kept
}

/// `codexExecLaunchArgs`.
pub fn codex_exec_launch_args(launch_args: Option<&str>) -> Vec<String> {
    let filtered = filter_launch_args(launch_args, &EXEC_FILTER);
    omit_feature_enables(&filtered, EXEC_DISABLED_FEATURES)
}

/// `codexMcpListLaunchArgs`.
pub fn codex_mcp_list_launch_args(launch_args: Option<&str>) -> Vec<String> {
    let filtered = filter_launch_args(launch_args, &MCP_LIST_FILTER);
    omit_feature_enables(&filtered, MCP_LIST_DISABLED_FEATURES)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn resolves_launch_args_with_environment_override() {
        assert_eq!(
            resolve_codex_launch_args(Some("--strict-config"), None),
            "--strict-config"
        );
        assert_eq!(
            resolve_codex_launch_args(
                Some("--strict-config"),
                Some("--cloud-skills-snapshot skills.json\\ ")
            ),
            "--cloud-skills-snapshot skills.json\\ "
        );
        assert_eq!(
            resolve_codex_launch_args(Some("--strict-config"), Some(" \t ")),
            "--strict-config"
        );
        assert_eq!(resolve_codex_launch_args(Some("  -c x  "), None), "-c x");
        assert_eq!(resolve_codex_launch_args(None, None), "");
        assert_eq!(resolve_codex_launch_args(Some("   "), None), "");
    }

    #[test]
    fn app_server_args_keep_the_unload_delay_and_append_launch_args() {
        assert_eq!(
            codex_app_server_args(Some("")),
            strings(&["app-server", "-c", "thread_unload_delay_secs=0"])
        );
        assert_eq!(
            codex_app_server_args(Some(r#"--config model=\"gpt-6.1-sol\" --strict-config"#)),
            strings(&[
                "app-server",
                "-c",
                "thread_unload_delay_secs=0",
                "--config",
                r#"model="gpt-6.1-sol""#,
                "--strict-config",
            ])
        );
        assert_eq!(
            codex_app_server_args(Some("-c thread_unload_delay_secs=1800")),
            strings(&[
                "app-server",
                "-c",
                "thread_unload_delay_secs=0",
                "-c",
                "thread_unload_delay_secs=1800",
            ])
        );
        let resolved = resolve_codex_launch_args(
            Some("--strict-config"),
            Some("--cloud-skills-snapshot skills.json\\ "),
        );
        assert_eq!(
            codex_app_server_args(Some(&resolved)),
            strings(&[
                "app-server",
                "-c",
                "thread_unload_delay_secs=0",
                "--cloud-skills-snapshot",
                "skills.json ",
            ])
        );
    }

    #[test]
    fn exec_and_mcp_list_filters_keep_only_supported_flags() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                r#"--strict-config --enable foo --listen off --config model="gpt 5""#,
                &[
                    "--strict-config",
                    "--enable",
                    "foo",
                    "--config",
                    "model=gpt 5",
                ],
                &["--enable", "foo", "--config", "model=gpt 5"],
            ),
            (
                "--enable hooks --enable=hooks --enable codex_hooks --enable=codex_hooks --enable apps --enable=apps --enable connectors --enable=connectors --enable plugins --enable=plugins --enable foo --disable hooks",
                &["--enable", "foo", "--disable", "hooks"],
                &[
                    "--enable",
                    "hooks",
                    "--enable=hooks",
                    "--enable",
                    "codex_hooks",
                    "--enable=codex_hooks",
                    "--enable",
                    "foo",
                    "--disable",
                    "hooks",
                ],
            ),
            (
                "--config --strict-config --enable --disable",
                &["--strict-config"],
                &[],
            ),
            (
                "--strict-config --oss --local-provider ollama --profile local -pwork -cmodel_provider=ollama --listen off --enable foo",
                &[
                    "--strict-config",
                    "--oss",
                    "--local-provider",
                    "ollama",
                    "--profile",
                    "local",
                    "-p=work",
                    "-c=model_provider=ollama",
                    "--enable",
                    "foo",
                ],
                &[
                    "--profile",
                    "local",
                    "-p=work",
                    "-c=model_provider=ollama",
                    "--enable",
                    "foo",
                ],
            ),
            (
                "--strict-config --oss --local-provider ollama --profile local -p=work -c=model_provider=ollama --listen off --enable foo",
                &[
                    "--strict-config",
                    "--oss",
                    "--local-provider",
                    "ollama",
                    "--profile",
                    "local",
                    "-p=work",
                    "-c=model_provider=ollama",
                    "--enable",
                    "foo",
                ],
                &[
                    "--profile",
                    "local",
                    "-p=work",
                    "-c=model_provider=ollama",
                    "--enable",
                    "foo",
                ],
            ),
            ("-c -p --enable", &[], &[]),
            ("--enable apps foo --enable", &[], &[]),
            (
                "--profile=x --local-provider=y -c",
                &["--profile=x", "--local-provider=y"],
                &["--profile=x"],
            ),
        ];

        for (input, exec_expected, mcp_expected) in cases {
            assert_eq!(
                codex_exec_launch_args(Some(input)),
                strings(exec_expected),
                "exec input={input:?}"
            );
            assert_eq!(
                codex_mcp_list_launch_args(Some(input)),
                strings(mcp_expected),
                "mcp input={input:?}"
            );
        }
    }
}
