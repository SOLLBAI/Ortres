#![allow(dead_code)]

//! Port of `apps/server/src/cloud/bootService.ts` lines 1–307 (part 1): the unit, plist and task
//! renderers and the service manager's types.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::cli_release::CLI_RELEASES_PAGE_URL;

use super::service_protocol::SERVICE_UNIT_ENV;
// Re-exported for the callers of the later parts, as the TS module does.
#[allow(unused_imports)]
pub use super::service_protocol::{
    service_unit_base_dir_of as boot_service_base_dir_of,
    service_unit_program_of as boot_service_program_of,
};

pub(super) const BOOT_SERVICE_NAME: &str = "ortres";
pub const BOOT_SERVICE_UNIT_FILE: &str = "ortres.service";
// `.service` suffix keeps the label distinct from the desktop app's bundle id, so launchd and
// TCC records never collide.
pub const BOOT_SERVICE_LAUNCHD_LABEL: &str = "com.ortres.service";
pub const BOOT_SERVICE_PLIST_FILE: &str = "com.ortres.service.plist";
pub const BOOT_SERVICE_LOG_FILE: &str = "boot-service.log";
/// `schtasks /Query /HRESULT` exits with this when the task is not registered.
pub(super) const WINDOWS_TASK_NOT_FOUND: u32 = 0x8007_0002;
/// Task Scheduler keeps its own copy; this one lets status and repair read the task back.
pub(super) const BOOT_SERVICE_TASK_FILE: &str = "ortres-task.xml";

/// systemd expands `%` specifiers, including in unquoted append-log paths.
fn escape_systemd_specifiers(value: &str) -> String {
    value.replace('%', "%%")
}

fn quote_systemd_value(value: &str) -> String {
    let escaped = escape_systemd_specifiers(value);
    if escaped
        .chars()
        .any(|char| ortres_shared::js_text::is_js_space(char) || matches!(char, '"' | '\'' | '\\'))
    {
        format!("\"{}\"", escaped.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        escaped
    }
}

/// Windows paths cannot contain `"`; only backslashes before the closing quote need doubling.
fn quote_windows_argument(value: &str) -> String {
    let trailing = value.len() - value.trim_end_matches('\\').len();
    format!("\"{value}{}\"", "\\".repeat(trailing))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootServicePlan {
    pub program: Vec<String>,
    pub base_dir: String,
    pub log_path: String,
    pub unit_path: String,
    pub install_bin_dir: Option<String>,
    /// The manager accepted a detached install; its outcome is written to `log_path`.
    pub handed_off: Option<bool>,
}

/// `BootServiceBaseDirUnsupportedError`, declared later in the TS file and thrown here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceBaseDirUnsupportedError {
    pub base_dir: String,
}

impl fmt::Display for BootServiceBaseDirUnsupportedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "systemd cannot run Ortres from {}: the path contains a quote, backslash or control character. Choose another T3 home with --base-dir.",
            serde_json::Value::from(self.base_dir.as_str())
        )
    }
}

impl std::error::Error for BootServiceBaseDirUnsupportedError {}

/// systemd refuses an executable with a quote, backslash or control character even when
/// quoted. The executable lives under the T3 home, so this also catches a home with a newline.
fn systemd_unsafe_value(plan: &BootServicePlan) -> bool {
    plan.program.first().is_some_and(|program| {
        program
            .chars()
            .any(|char| char.is_ascii_control() || matches!(char, '"' | '\'' | '\\'))
    })
}

/// Service units cannot rely on the user's shell or PATH.
pub fn render_boot_service_unit(
    plan: &BootServicePlan,
) -> Result<String, BootServiceBaseDirUnsupportedError> {
    if systemd_unsafe_value(plan) {
        return Err(BootServiceBaseDirUnsupportedError {
            base_dir: plan.base_dir.clone(),
        });
    }
    // The user manager has no reliable network-online target; server networking retries itself.
    let mut lines = vec![
        "[Unit]".to_string(),
        "Description=Ortres server".to_string(),
        "StartLimitIntervalSec=300".to_string(),
        "StartLimitBurst=5".to_string(),
        String::new(),
        "[Service]".to_string(),
        "Type=simple".to_string(),
        "WorkingDirectory=%h".to_string(),
        format!(
            "Environment=ORTRES_HOME={}",
            quote_systemd_value(&plan.base_dir)
        ),
    ];
    if let Some(install_bin_dir) = &plan.install_bin_dir {
        lines.push(format!(
            "Environment=ORTRES_INSTALL_BIN_DIR={}",
            quote_systemd_value(install_bin_dir)
        ));
    }
    let program: Vec<String> = plan
        .program
        .iter()
        .map(|part| quote_systemd_value(part))
        .collect();
    let log_path = escape_systemd_specifiers(&plan.log_path);
    lines.extend([
        format!("Environment={SERVICE_UNIT_ENV}={BOOT_SERVICE_UNIT_FILE}"),
        format!("ExecStart={}", program.join(" ")),
        // Let the launcher mark an explicit stop before it signals the server.
        // systemd still SIGKILLs the whole cgroup if graceful shutdown times out.
        "KillMode=mixed".to_string(),
        // Helpers share this cgroup; default OOMPolicy=stop would stop the unit if one is OOM-killed.
        "OOMPolicy=continue".to_string(),
        "Restart=always".to_string(),
        "RestartSec=5".to_string(),
        // Weights favor the server over the sibling agents slice; IOWeight needs a delegated io controller.
        "CPUWeight=1000".to_string(),
        "IOWeight=1000".to_string(),
        // Reclaim takes the agents' unprotected pages first. The kernel caps this at the
        // protection of user.slice and user@.service, which only root can grant.
        "MemoryLow=1536M".to_string(),
        // A user manager's own score, the lowest it may set: below its other services (200) and agents (800).
        // `t3 service protect` lowers it further through a drop-in.
        "OOMScoreAdjust=100".to_string(),
        // systemd-oomd ignores this preference when the watched cgroup is root-owned, as user-1000.slice usually is.
        "ManagedOOMPreference=avoid".to_string(),
        format!("StandardOutput=append:{log_path}"),
        format!("StandardError=append:{log_path}"),
        String::new(),
        "[Install]".to_string(),
        "WantedBy=default.target".to_string(),
        String::new(),
    ]);
    Ok(lines.join("\n"))
}

fn escape_xml_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Launch agents cannot rely on the user's shell or PATH.
pub fn render_boot_service_plist(
    plan: &BootServicePlan,
    home_dir: &str,
    environment_path: &str,
) -> String {
    // Allow 90s stops for update handoffs.
    // Interactive avoids background throttling.
    // AbandonProcessGroup=false reaps agents only on launcher exit, preserving them across child updates.
    let mut lines = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_string(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#.to_string(),
        r#"<plist version="1.0">"#.to_string(),
        "<dict>".to_string(),
        "  <key>Label</key>".to_string(),
        format!("  <string>{BOOT_SERVICE_LAUNCHD_LABEL}</string>"),
        "  <key>ProgramArguments</key>".to_string(),
        "  <array>".to_string(),
    ];
    lines.extend(
        plan.program
            .iter()
            .map(|argument| format!("    <string>{}</string>", escape_xml_text(argument))),
    );
    lines.extend([
        "  </array>".to_string(),
        "  <key>EnvironmentVariables</key>".to_string(),
        "  <dict>".to_string(),
        "    <key>PATH</key>".to_string(),
        format!("    <string>{}</string>", escape_xml_text(environment_path)),
        "    <key>ORTRES_HOME</key>".to_string(),
        format!("    <string>{}</string>", escape_xml_text(&plan.base_dir)),
    ]);
    if let Some(install_bin_dir) = &plan.install_bin_dir {
        lines.extend([
            "    <key>ORTRES_INSTALL_BIN_DIR</key>".to_string(),
            format!("    <string>{}</string>", escape_xml_text(install_bin_dir)),
        ]);
    }
    let log_path = escape_xml_text(&plan.log_path);
    lines.extend([
        format!("    <key>{SERVICE_UNIT_ENV}</key>"),
        format!("    <string>{BOOT_SERVICE_PLIST_FILE}</string>"),
        "  </dict>".to_string(),
        "  <key>WorkingDirectory</key>".to_string(),
        format!("  <string>{}</string>", escape_xml_text(home_dir)),
        "  <key>RunAtLoad</key>".to_string(),
        "  <true/>".to_string(),
        "  <key>KeepAlive</key>".to_string(),
        "  <true/>".to_string(),
        "  <key>ThrottleInterval</key>".to_string(),
        "  <integer>5</integer>".to_string(),
        "  <key>ExitTimeOut</key>".to_string(),
        "  <integer>90</integer>".to_string(),
        "  <key>ProcessType</key>".to_string(),
        "  <string>Interactive</string>".to_string(),
        "  <key>StandardOutPath</key>".to_string(),
        format!("  <string>{log_path}</string>"),
        "  <key>StandardErrorPath</key>".to_string(),
        format!("  <string>{log_path}</string>"),
        "</dict>".to_string(),
        "</plist>".to_string(),
        String::new(),
    ]);
    lines.join("\n")
}

/// `plist=$1; target=$2; shift 2; "$@"; status=$?; rm -f "$plist"; launchctl bootout "$target" >/dev/null 2>&1 || true; exit "$status"`.
pub(super) const LAUNCHD_HANDOFF_SCRIPT: &str = r#"plist=$1; target=$2; shift 2; "$@"; status=$?; rm -f "$plist"; launchctl bootout "$target" >/dev/null 2>&1 || true; exit "$status""#;
/// Shell, not `ortres service restart`: the unit's launcher copy lacks the modules a CLI command loads.
pub(super) const LAUNCHD_RELOAD_SCRIPT: &str = r#"launchctl bootout --wait "$1"; launchctl enable "$1"; launchctl bootstrap "$2" "$3" || launchctl bootstrap "$2" "$3""#;

/// A one-shot agent that runs the install or reload after the running agent exits.
pub(super) fn render_launchd_handoff_plist(
    label: &str,
    program: &[String],
    home_dir: &str,
    environment_path: &str,
    install_bin_dir: Option<&str>,
    log_path: &str,
) -> String {
    let mut lines = vec![
        r#"<?xml version="1.0" encoding="UTF-8"?>"#.to_string(),
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#.to_string(),
        r#"<plist version="1.0">"#.to_string(),
        "<dict>".to_string(),
        "  <key>Label</key>".to_string(),
        format!("  <string>{}</string>", escape_xml_text(label)),
        "  <key>ProgramArguments</key>".to_string(),
        "  <array>".to_string(),
    ];
    lines.extend(
        program
            .iter()
            .map(|argument| format!("    <string>{}</string>", escape_xml_text(argument))),
    );
    lines.extend([
        "  </array>".to_string(),
        "  <key>EnvironmentVariables</key>".to_string(),
        "  <dict>".to_string(),
        "    <key>HOME</key>".to_string(),
        format!("    <string>{}</string>", escape_xml_text(home_dir)),
        "    <key>PATH</key>".to_string(),
        format!("    <string>{}</string>", escape_xml_text(environment_path)),
    ]);
    if let Some(install_bin_dir) = install_bin_dir {
        lines.extend([
            "    <key>ORTRES_INSTALL_BIN_DIR</key>".to_string(),
            format!("    <string>{}</string>", escape_xml_text(install_bin_dir)),
        ]);
    }
    let log_path = escape_xml_text(log_path);
    lines.extend([
        format!("    <key>{SERVICE_UNIT_ENV}</key>"),
        "    <string></string>".to_string(),
        "  </dict>".to_string(),
        "  <key>WorkingDirectory</key>".to_string(),
        format!("  <string>{}</string>", escape_xml_text(home_dir)),
        "  <key>RunAtLoad</key>".to_string(),
        "  <true/>".to_string(),
        "  <key>KeepAlive</key>".to_string(),
        "  <false/>".to_string(),
        "  <key>StandardOutPath</key>".to_string(),
        format!("  <string>{log_path}</string>"),
        "  <key>StandardErrorPath</key>".to_string(),
        format!("  <string>{log_path}</string>"),
        "</dict>".to_string(),
        "</plist>".to_string(),
        String::new(),
    ]);
    lines.join("\n")
}

/// Task Scheduler can neither set variables nor redirect output, so the launcher takes them as
/// flags. A console program started by a task opens a window unless a headless console hosts it.
/// No XML declaration: the file is written as UTF-16LE with a BOM (see `encode_service_task`).
pub fn render_boot_service_task(
    plan: &BootServicePlan,
    user_id: &str,
    home_dir: &str,
    conhost_path: &str,
) -> String {
    let launcher_arguments = plan
        .program
        .iter()
        .map(String::as_str)
        .chain([
            "--base-dir",
            &plan.base_dir,
            "--log-file",
            &plan.log_path,
            "--service-unit",
            BOOT_SERVICE_TASK_FILE,
        ])
        .map(quote_windows_argument)
        .collect::<Vec<_>>()
        .join(" ");
    let user_id = escape_xml_text(user_id);
    // conhost reports exit code 0 whatever the launcher returns, so restart-on-failure never
    // fires. A repeating trigger with IgnoreNew starts the task again within a minute instead.
    // Priority 5 is normal; the default 7 runs below it.
    [
        r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">"#,
        "  <RegistrationInfo>",
        "    <Description>Ortres server</Description>",
        "  </RegistrationInfo>",
        "  <Triggers>",
        "    <LogonTrigger>",
        &format!("      <UserId>{user_id}</UserId>"),
        "    </LogonTrigger>",
        "    <TimeTrigger>",
        "      <StartBoundary>2000-01-01T00:00:00</StartBoundary>",
        "      <Repetition>",
        "        <Interval>PT1M</Interval>",
        "      </Repetition>",
        "    </TimeTrigger>",
        "  </Triggers>",
        "  <Principals>",
        r#"    <Principal id="Author">"#,
        &format!("      <UserId>{user_id}</UserId>"),
        "      <LogonType>InteractiveToken</LogonType>",
        "      <RunLevel>LeastPrivilege</RunLevel>",
        "    </Principal>",
        "  </Principals>",
        "  <Settings>",
        "    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
        "    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
        "    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
        "    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
        "    <Priority>5</Priority>",
        "  </Settings>",
        r#"  <Actions Context="Author">"#,
        "    <Exec>",
        &format!("      <Command>{}</Command>", escape_xml_text(conhost_path)),
        &format!(
            "      <Arguments>--headless {}</Arguments>",
            escape_xml_text(&launcher_arguments)
        ),
        &format!(
            "      <WorkingDirectory>{}</WorkingDirectory>",
            escape_xml_text(home_dir)
        ),
        "    </Exec>",
        "  </Actions>",
        "</Task>",
        "",
    ]
    .join("\n")
}

/// `BootServiceCommandError`, declared later in the TS file; a [`BootServiceStep`] fails with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootServiceCommandError {
    pub step: String,
    pub exit_code: Option<i32>,
    pub stdout_length: Option<usize>,
    pub stderr_length: Option<usize>,
    pub cause: Option<String>,
}

impl fmt::Display for BootServiceCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let step = &self.step;
        match self.exit_code {
            None => write!(f, "Background setup failed while {step}.")?,
            Some(code) => write!(
                f,
                "Background setup failed while {step} (exit code {code})."
            )?,
        }
        if step.starts_with("downloading the t3 release") {
            write!(
                f,
                " This release's CLI archives are listed at {CLI_RELEASES_PAGE_URL}; if none fits this machine, use the desktop app instead."
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for BootServiceCommandError {}

pub type BootServiceStepRun = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), BootServiceCommandError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub enum BootServiceStepAction {
    Command {
        command: String,
        args: Vec<String>,
    },
    /// A step no command can do, such as waiting for the Windows launcher to exit.
    Run(BootServiceStepRun),
}

#[derive(Clone)]
pub struct BootServiceStep {
    pub step: String,
    /// Non-zero exit is logged and ignored.
    pub optional: bool,
    pub timeout: Option<Duration>,
    pub action: BootServiceStepAction,
}

/// Must exceed systemd TimeoutStopSec and launchd ExitTimeOut (both 90s) to avoid shutdown races.
pub(super) const STOP_STEP_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Default)]
pub struct BootServiceHandoff {
    pub prepare: Vec<BootServiceStep>,
    pub restart: Vec<BootServiceStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootServiceManagerKind {
    Systemd,
    Launchd,
    Schtasks,
}

impl BootServiceManagerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Launchd => "launchd",
            Self::Schtasks => "schtasks",
        }
    }
}

pub type BootServiceRender = Arc<
    dyn Fn(&BootServicePlan) -> Result<String, BootServiceBaseDirUnsupportedError> + Send + Sync,
>;

#[derive(Clone)]
pub struct BootServiceManager {
    pub kind: BootServiceManagerKind,
    pub unit_path: String,
    pub render: BootServiceRender,
    pub stop: Vec<BootServiceStep>,
    pub activate: Vec<BootServiceStep>,
    pub restart: Vec<BootServiceStep>,
    /// Queue a restart owned by the manager, since stopping would kill the caller.
    pub handoff: Option<BootServiceHandoff>,
    pub deactivate: Vec<BootServiceStep>,
    pub finalize: Vec<BootServiceStep>,
}

pub mod boot_service_unit_path;
pub mod default_systemd_unit_dir;
pub mod plan_for_unit;
pub mod takeover;
pub mod with_stopped;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::cloud::service_protocol::service_unit_log_path_of;

    fn plan(base_dir: &str) -> BootServicePlan {
        BootServicePlan {
            program: vec![
                format!("{base_dir}/runtime/versions/1.2.3/t3"),
                "__service-launcher".to_string(),
            ],
            base_dir: base_dir.to_string(),
            log_path: format!("{base_dir}/userdata/logs/boot-service.log"),
            unit_path: "/home/theo/.config/systemd/user/ortres.service".to_string(),
            ..BootServicePlan::default()
        }
    }

    fn unit(base_dir: &str) -> String {
        render_boot_service_unit(&plan(base_dir)).unwrap()
    }

    fn plist(base_dir: &str) -> String {
        render_boot_service_plist(&plan(base_dir), "/Users/theo", "/usr/bin")
    }

    fn task(base_dir: &str) -> String {
        render_boot_service_task(
            &plan(base_dir),
            "PC\\theo",
            "C:\\Users\\theo",
            "C:\\Windows\\System32\\conhost.exe",
        )
    }

    #[test]
    fn reads_the_served_home_and_log_back_out_of_a_rendered_unit_plist_or_task() {
        for (rendered, base_dir) in [
            (unit("/home/theo/.t3"), "/home/theo/.t3"),
            (unit("/home/theo/T3 Data/100%"), "/home/theo/T3 Data/100%"),
            (plist("/Users/theo/a&b"), "/Users/theo/a&b"),
            (
                task("C:\\Users\\theo\\T3 a&b\\"),
                "C:\\Users\\theo\\T3 a&b\\",
            ),
        ] {
            assert_eq!(
                boot_service_base_dir_of(&rendered).as_deref(),
                Some(base_dir)
            );
        }
        assert_eq!(
            service_unit_log_path_of(&unit("/home/theo/T3 Data/100%")).as_deref(),
            Some("/home/theo/T3 Data/100%/userdata/logs/boot-service.log")
        );
        assert_eq!(
            service_unit_log_path_of(&plist("/Users/theo/a&b")).as_deref(),
            Some("/Users/theo/a&b/userdata/logs/boot-service.log")
        );
        assert_eq!(boot_service_base_dir_of("[Service]\nExecStart=/x\n"), None);
    }

    #[test]
    fn protects_the_server_unit_from_agents_under_cpu_and_memory_pressure() {
        let unit = unit("/home/theo/.t3");
        let service = &unit[unit.find("[Service]").unwrap()..unit.find("[Install]").unwrap()];
        for line in [
            "CPUWeight=1000",
            "IOWeight=1000",
            "MemoryLow=1536M",
            "OOMScoreAdjust=100",
            "OOMPolicy=continue",
        ] {
            assert!(service.split('\n').any(|candidate| candidate == line));
        }
    }

    #[test]
    fn reads_the_launcher_back_out_of_a_unit_a_plist_and_a_task() {
        for (rendered, base_dir) in [
            (
                unit("/home/theo/T3 Data/100%$x"),
                "/home/theo/T3 Data/100%$x",
            ),
            (plist("/Users/theo/a&b <c>"), "/Users/theo/a&b <c>"),
            (
                task("C:\\Users\\theo\\T3 a&b <c>"),
                "C:\\Users\\theo\\T3 a&b <c>",
            ),
        ] {
            assert_eq!(
                boot_service_program_of(&rendered),
                Some(format!("{base_dir}/runtime/versions/1.2.3/t3"))
            );
        }
    }

    // systemd rejects a unit whose executable has a control character, quote or backslash, even quoted.
    #[test]
    fn refuses_a_unit_that_systemd_cannot_load() {
        for base_dir in [
            "/home/theo/T3 \"Data\"",
            "/home/theo/Theo's T3",
            "/home/theo/T3\\Data",
            "/home/theo/T3\nData",
        ] {
            assert_eq!(
                render_boot_service_unit(&plan(base_dir)),
                Err(BootServiceBaseDirUnsupportedError {
                    base_dir: base_dir.to_string()
                })
            );
        }
        assert_eq!(
            BootServiceBaseDirUnsupportedError {
                base_dir: "/a\"b\n".to_string()
            }
            .to_string(),
            "systemd cannot run Ortres from \"/a\\\"b\\n\": the path contains a quote, backslash or control character. Choose another T3 home with --base-dir."
        );
    }

    #[test]
    fn command_errors_name_the_step_and_exit_code() {
        let error = |step: &str, exit_code| {
            BootServiceCommandError {
                step: step.to_string(),
                exit_code,
                ..BootServiceCommandError::default()
            }
            .to_string()
        };
        assert_eq!(
            error("reloading systemd user units", Some(1)),
            "Background setup failed while reloading systemd user units (exit code 1)."
        );
        assert!(
            error("downloading the t3 release checksums", None)
                .starts_with("Background setup failed while downloading the t3 release checksums. This release's CLI archives are listed at https://")
        );
    }

    #[test]
    fn install_bin_dir_is_rendered_only_when_set() {
        let mut plan = plan("/home/theo/.t3");
        assert!(!unit("/home/theo/.t3").contains("ORTRES_INSTALL_BIN_DIR"));
        plan.install_bin_dir = Some("/opt/my bin".to_string());
        assert!(
            render_boot_service_unit(&plan)
                .unwrap()
                .contains("\nEnvironment=ORTRES_INSTALL_BIN_DIR=\"/opt/my bin\"\n")
        );
        assert!(
            render_boot_service_plist(&plan, "/h", "/p").contains(
                "    <key>ORTRES_INSTALL_BIN_DIR</key>\n    <string>/opt/my bin</string>\n"
            )
        );
    }
}
