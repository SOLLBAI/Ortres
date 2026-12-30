#![allow(dead_code)]
//! Triage prompts and context, ported from `apps/server/src/triage/triagePrompt.ts`.

/// Keep `TRIAGE_PLAYBOOK` byte-identical to `.github/triage/PLAYBOOK.md` after unescaping backticks and backslashes.
pub const TRIAGE_PLAYBOOK: &str = include_str!("../../../../../.github/triage/PLAYBOOK.md");

/// Where the session started: the `t3 triage` CLI, or "Triage an issue" in a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriageEntry {
    Cli {
        cli_version: String,
        launched_as: String,
    },
    App {
        client: String,
    },
}

/// A clone the server made before the session started, or why it could not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriageSourceClone {
    Cloned {
        directory: String,
        r#ref: String,
        commit: String,
        server_version: String,
    },
    Cloning {
        directory: String,
        r#ref: String,
        commit: String,
        server_version: String,
    },
    Failed {
        server_version: String,
        reason: String,
    },
}

/// `TriageContextInput["paths"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriagePaths {
    pub state_dir: String,
    pub db_path: String,
    pub settings_path: String,
    pub logs_dir: String,
    /// Only a server without Node writes it.
    pub server_log_path: Option<String>,
    pub service_log_path: String,
    pub desktop_backend_log_glob: String,
    pub relay_client_log_path: String,
    pub provider_event_log_path: String,
    pub terminal_logs_dir: String,
    pub provider_status_cache_dir: String,
    pub secrets_dir: String,
    pub source_cache_dir: String,
}

/// `TriageContextInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageContextInput {
    pub generated_at: String,
    pub entry: TriageEntry,
    pub os: String,
    pub node_version: String,
    pub server: String,
    pub source_clone: Option<TriageSourceClone>,
    pub paths: TriagePaths,
}

fn composer_file_link_basename(path: &str) -> &str {
    let slash = path.rfind('/');
    let backslash = path.rfind('\\');
    let separator = match (slash, backslash) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(index), None) | (None, Some(index)) => Some(index),
        (None, None) => None,
    };
    match separator {
        Some(index) => path.get(index + 1..).unwrap_or(path),
        None => path,
    }
}

fn escape_markdown_link_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for ch in label.chars() {
        if matches!(ch, '\\' | '[' | ']' | '*' | '_' | '&') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn encode_uri(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for ch in value.chars() {
        if ch.is_ascii()
            && (ch.is_ascii_alphanumeric()
                || matches!(
                    ch,
                    ';' | ','
                        | '/'
                        | '?'
                        | ':'
                        | '@'
                        | '&'
                        | '='
                        | '+'
                        | '$'
                        | '-'
                        | '_'
                        | '.'
                        | '!'
                        | '~'
                        | '*'
                        | '\''
                        | '('
                        | ')'
                        | '#'
                ))
        {
            out.push(ch);
        } else {
            let mut buffer = [0u8; 4];
            for byte in ch.encode_utf8(&mut buffer).bytes() {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
    out
}

fn encode_markdown_link_destination(path: &str) -> String {
    encode_uri(path)
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('&', "%26")
        .replace('#', "%23")
        .replace('?', "%3F")
        .replace('\\', "%5C")
}

fn is_uri_or_rooted_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if matches!(bytes.first(), Some(b'/' | b'\\')) {
        return true;
    }
    let Some(first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let mut index = 1usize;
    while let Some(byte) = bytes.get(index) {
        if *byte == b':' {
            return true;
        }
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')) {
            return false;
        }
        index += 1;
    }
    false
}

fn needs_dot_slash_prefix(path: &str, encoded_destination: &str) -> bool {
    !path.is_empty()
        && !is_uri_or_rooted_path(path)
        && (path.starts_with('#') || encoded_destination.contains("%23"))
}

fn serialize_composer_file_link(path: &str) -> String {
    let label = escape_markdown_link_label(composer_file_link_basename(path));
    let destination = encode_markdown_link_destination(path);
    let destination = if needs_dot_slash_prefix(path, &destination) {
        format!("./{destination}")
    } else {
        destination
    };
    format!("[{label}]({destination})")
}

/// Windows .cmd shims cannot carry a multiline playbook in argv; point to the file instead.
pub fn build_triage_launch_prompt(prompt_file_path: &str) -> String {
    format!(
        "Read the file \"{prompt_file_path}\" and follow its instructions exactly: it is your Ortres triage playbook, and it starts with asking the user what went wrong."
    )
}

/// The composer text an in-app session opens with. The file link renders as a
/// chip, and the user writes what went wrong after it, so the first turn
/// already carries the description.
pub fn build_triage_app_prompt(prompt_file_path: &str) -> String {
    format!(
        "Read {} and follow it. ",
        serialize_composer_file_link(prompt_file_path)
    )
}

pub fn build_triage_seed_prompt(context_file_path: &str, entry: &TriageEntry) -> String {
    let session = match entry {
        TriageEntry::Cli { .. } => "with `t3 triage`",
        TriageEntry::App { .. } => "from the Ortres app",
    };
    let follow = match entry {
        TriageEntry::Cli { .. } => {
            "Follow the playbook below, starting by asking the user what went wrong."
        }
        TriageEntry::App { .. } => {
            "Follow the playbook below. The message that sent you here may already describe what went wrong; if it does not, start by asking."
        }
    };
    format!(
        "An Ortres user is having a problem with their install and started this session {session}.\n\nMachine facts (versions, OS, paths, server liveness) are in the triage context file:\n\n    {context_file_path}\n\n{follow}\n\n---\n\n{TRIAGE_PLAYBOOK}"
    )
}

struct EntryLines {
    generated_by: String,
    before: String,
    after: Option<String>,
}

fn entry_lines(entry: &TriageEntry) -> EntryLines {
    match entry {
        TriageEntry::Cli {
            cli_version,
            launched_as,
        } => EntryLines {
            generated_by: "`t3 triage`".to_owned(),
            before: format!(
                "- Triage CLI version: {cli_version} (the `t3` that ran this command; the bug may have happened on another build)"
            ),
            after: Some(format!("- CLI launched as: {launched_as}")),
        },
        TriageEntry::App { client } => EntryLines {
            generated_by: "the Ortres app".to_owned(),
            before: format!(
                "- Started from: {client} (the client the user pressed \"Triage an issue\" in; the bug may have happened on another device)"
            ),
            after: None,
        },
    }
}

fn source_section(clone: &TriageSourceClone) -> String {
    match clone {
        TriageSourceClone::Failed {
            server_version,
            reason,
        } => format!(
            "\n## Source\n\nThe server could not clone the source for its version ({server_version}): {reason}\nClone it as step 4 describes.\n"
        ),
        TriageSourceClone::Cloned {
            directory,
            r#ref,
            commit,
            server_version,
        }
        | TriageSourceClone::Cloning {
            directory,
            r#ref,
            commit,
            server_version,
        } => {
            let cloning = matches!(clone, TriageSourceClone::Cloning { .. });
            let verb = if cloning {
                "The server is cloning"
            } else {
                "The server cloned"
            };
            let what = if r#ref == "main" {
                format!("main, since its version ({server_version}) has no release tag")
            } else {
                format!("the source for its own version ({server_version})")
            };
            let wait = if cloning {
                "\nThe folder appears only when the clone is complete. Wait for it instead of\ncloning again. If it has not appeared after a few minutes, clone as step 4\ndescribes.\n"
            } else {
                ""
            };
            format!(
                "\n## Source\n\n{verb} {what}:\n\n    {directory}  ({ref_name}, commit {commit})\n{wait}\nUse it when the bug happened on this server's build. When it happened on another\nbuild, clone that version as step 4 describes.\n",
                ref_name = r#ref
            )
        }
    }
}

const IN_APP_SECTION: &str = "\n## This session runs inside Ortres\n\nYou are a thread inside the Ortres server described above. Stopping,\nrestarting, or killing that server, its service, or the desktop app ends this\nsession. When a fix needs one of those, give the user the exact steps and let\nthem do it. The database is in use by that server: read it, never lock it.\n";

/// `buildTriageContext`.
pub fn build_triage_context(input: &TriageContextInput) -> String {
    let entry = entry_lines(&input.entry);
    let after_part = match &entry.after {
        Some(after) => format!("{after}\n"),
        None => String::new(),
    };
    let in_app = match &input.entry {
        TriageEntry::App { .. } => IN_APP_SECTION,
        TriageEntry::Cli { .. } => "",
    };
    let source = match &input.source_clone {
        Some(clone) => source_section(clone),
        None => String::new(),
    };
    let server_log = match &input.paths.server_log_path {
        Some(path) => {
            format!("- Server log (ndjson, with one rotated copy `.1`): {path}\n")
        }
        None => String::new(),
    };
    format!(
        "# Ortres triage context\n\nGenerated by {} at {}.\n\n{}\n- OS: {}\n- Node: {}\n{}- Server process: {}\n- Repo: https://github.com/SOLLBAI/Ortres\n{}{}\n## Paths\n\n- State dir: {}\n- Database (SQLite; write only with the user's explicit permission): {}\n- Settings: {}\n- Logs dir: {}\n{}- Service log (systemd/launchd service installs only): {}\n- Desktop backend logs (glob; one file per backend plus rotated copies; written only when a backend crashes or fails to start): {}\n- Ortres Connect tunnel log (ndjson; what the server logged about its cloudflared connector, with rotated copies `.1` and `.2`): {}\n- Provider event log: {}\n- Terminal logs: {}\n- Provider status cache: {}\n- Secrets dir (NEVER read this): {}\n- Source cache dir (clone the repo here): {}\n",
        entry.generated_by,
        input.generated_at,
        entry.before,
        input.os,
        input.node_version,
        after_part,
        input.server,
        in_app,
        source,
        input.paths.state_dir,
        input.paths.db_path,
        input.paths.settings_path,
        input.paths.logs_dir,
        server_log,
        input.paths.service_log_path,
        input.paths.desktop_backend_log_glob,
        input.paths.relay_client_log_path,
        input.paths.provider_event_log_path,
        input.paths.terminal_logs_dir,
        input.paths.provider_status_cache_dir,
        input.paths.secrets_dir,
        input.paths.source_cache_dir,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn context_input() -> TriageContextInput {
        TriageContextInput {
            generated_at: "2026-09-24T00:00:00.000Z".to_owned(),
            entry: TriageEntry::Cli {
                cli_version: "0.0.1".to_owned(),
                launched_as: "t3 triage".to_owned(),
            },
            os: "linux x64 (7.2.0)".to_owned(),
            node_version: "v26.8.2".to_owned(),
            server: "not running".to_owned(),
            source_clone: None,
            paths: TriagePaths {
                state_dir: "/home/u/.t3/userdata".to_owned(),
                db_path: "/home/u/.t3/userdata/state.sqlite".to_owned(),
                settings_path: "/home/u/.t3/userdata/settings.json".to_owned(),
                logs_dir: "/home/u/.t3/userdata/logs".to_owned(),
                server_log_path: None,
                service_log_path: "/home/u/.t3/userdata/logs/boot-service.log".to_owned(),
                desktop_backend_log_glob: "/home/u/.t3/userdata/logs/server-child*.log*".to_owned(),
                relay_client_log_path: "/home/u/.t3/userdata/logs/relay-client.ndjson".to_owned(),
                provider_event_log_path: "/home/u/.t3/userdata/logs/provider/events.log".to_owned(),
                terminal_logs_dir: "/home/u/.t3/userdata/logs/terminals".to_owned(),
                provider_status_cache_dir: "/home/u/.t3/caches".to_owned(),
                secrets_dir: "/home/u/.t3/userdata/secrets".to_owned(),
                source_cache_dir: "/home/u/.t3/source".to_owned(),
            },
        }
    }

    #[test]
    fn stays_byte_identical_to_the_canonical_playbook() {
        let canonical = include_str!("../../../../../.github/triage/PLAYBOOK.md");
        assert_eq!(TRIAGE_PLAYBOOK, canonical);
        assert!(TRIAGE_PLAYBOOK.starts_with("# Ortres triage playbook\n"));
    }

    #[test]
    fn launch_prompt_stays_a_single_argv_safe_line_naming_the_prompt_file() {
        let path = r"C:\Users\a b\.t3\userdata\triage\x\prompt.md";
        let launch = build_triage_launch_prompt(path);
        assert!(!launch.contains('\n'));
        assert!(launch.contains(path));
        assert!(launch.chars().count() < 1_000);
        assert_eq!(
            launch,
            format!(
                "Read the file \"{path}\" and follow its instructions exactly: it is your Ortres triage playbook, and it starts with asking the user what went wrong."
            )
        );
    }

    #[test]
    fn context_file_labels_the_cli_version_as_the_clis_not_the_users_build() {
        let mut input = context_input();
        input.entry = TriageEntry::Cli {
            cli_version: "0.0.42".to_owned(),
            launched_as: "npx t3 triage".to_owned(),
        };
        input.server =
            "running (pid 42, http://127.0.0.1:3773, version 0.0.43-nightly.20260923.2173)"
                .to_owned();
        let context = build_triage_context(&input);
        assert!(!context.contains("Installed version"));
        assert!(!context.contains("Release tag"));
        assert!(context.contains("- Triage CLI version: 0.0.42 ("));
        assert!(context.contains("version 0.0.43-nightly.20260923.2173"));
        assert!(!context.contains("runs inside Ortres"));
    }

    #[test]
    fn in_app_context_warns_the_agent_off_its_own_server_and_points_at_the_clone_in_progress() {
        let mut input = context_input();
        input.entry = TriageEntry::App {
            client: "Ortres Desktop version 0.1.1 on macos".to_owned(),
        };
        input.server = "running (pid 42, version 0.1.1); this session runs inside it".to_owned();
        input.source_clone = Some(TriageSourceClone::Cloning {
            directory: "/home/u/.t3/source/abc123".to_owned(),
            r#ref: "v0.1.1".to_owned(),
            commit: "abc123".to_owned(),
            server_version: "0.1.1".to_owned(),
        });
        let context = build_triage_context(&input);
        assert!(!context.contains("Triage CLI version"));
        assert!(context.contains("- Started from: Ortres Desktop version 0.1.1 on macos ("));
        assert!(context.contains("## This session runs inside Ortres"));
        assert!(context.contains("/home/u/.t3/source/abc123  (v0.1.1, commit abc123)"));
        assert!(context.contains("Wait for it instead of\ncloning again."));
    }

    #[test]
    fn app_prompt_links_the_prompt_file_and_seed_prompts_branch_on_the_entry() {
        assert_eq!(
            build_triage_app_prompt("/home/u/.t3/userdata/triage/x/prompt.md"),
            "Read [prompt.md](/home/u/.t3/userdata/triage/x/prompt.md) and follow it. "
        );
        assert_eq!(
            build_triage_app_prompt(r"C:\Users\a b\prompt.md"),
            "Read [prompt.md](C:%5CUsers%5Ca%20b%5Cprompt.md) and follow it. "
        );
        let cli = build_triage_seed_prompt(
            "/tmp/context.md",
            &TriageEntry::Cli {
                cli_version: "0.0.42".to_owned(),
                launched_as: "npx t3 triage".to_owned(),
            },
        );
        assert!(cli.starts_with(
            "An Ortres user is having a problem with their install and started this session with `t3 triage`.\n\nMachine facts"
        ));
        assert!(
            cli.contains("Follow the playbook below, starting by asking the user what went wrong.")
        );
        assert!(cli.ends_with(TRIAGE_PLAYBOOK));
        let app = build_triage_seed_prompt(
            "/tmp/context.md",
            &TriageEntry::App {
                client: "Desktop".to_owned(),
            },
        );
        assert!(app.contains("started this session from the Ortres app."));
        assert!(app.contains("if it does not, start by asking."));
    }
}
