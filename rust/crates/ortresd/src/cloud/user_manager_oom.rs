#![allow(dead_code)]

//! Ported from `apps/server/src/cloud/userManagerOom.ts`.

pub const RESTORE_OOMD_WATCH_SCRIPT: &str = r#"unit=$(systemctl --user show --property=ControlGroup --value -- -.slice) || exit 0
unit=${unit##*/}
case $unit in user@*.service) ;; *) exit 0 ;; esac
show() { systemctl show --property="$1" --value "$unit"; }
[ "$(show ManagedOOMMemoryPressure)" = kill ] || exit 0
limit=$(show ManagedOOMMemoryPressureLimit)
case $limit in '' | *[!0-9]*) exit 0 ;; esac
p=$(( (limit * 10000 + 2147483648) / 4294967296 ))
set -- ManagedOOMMemoryPressure=kill "ManagedOOMMemoryPressureLimit=$((p / 100)).$(printf %02d $((p % 100)))%"
duration=$(show ManagedOOMMemoryPressureDurationUSec)
case $duration in "" | infinity | "[not set]") ;; *) set -- "$@" "ManagedOOMMemoryPressureDurationSec=$duration" ;; esac
exec systemctl --user set-property --runtime -- -.slice "$@"
"#;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use std::process::Command;

    use super::*;

    #[cfg(not(windows))]
    fn shell_program() -> String {
        "/bin/sh".to_string()
    }

    #[cfg(windows)]
    fn shell_program() -> String {
        let mut candidates = Vec::new();
        if let Ok(program_files) = std::env::var("ProgramFiles") {
            candidates.push(format!("{program_files}\\Git\\bin\\sh.exe"));
            candidates.push(format!("{program_files}\\Git\\usr\\bin\\sh.exe"));
        }
        if let Ok(program_files) = std::env::var("ProgramFiles(x86)") {
            candidates.push(format!("{program_files}\\Git\\bin\\sh.exe"));
        }
        candidates
            .into_iter()
            .find(|path| Path::new(path).exists())
            .unwrap_or_else(|| "sh".to_string())
    }

    #[cfg(not(windows))]
    fn shell_path(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[cfg(windows)]
    fn shell_path(path: &Path) -> String {
        let text = path.to_string_lossy().replace('\\', "/");
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            format!("/{}{}", text[..1].to_ascii_lowercase(), &text[2..])
        } else {
            text
        }
    }

    fn run_script_case(
        cgroup: &str,
        mode: &str,
        limit: &str,
        duration: &str,
        expected: Option<&str>,
    ) {
        let root = tempfile::tempdir().expect("tempdir");
        let calls = root.path().join("calls");
        let systemctl = root.path().join("systemctl");
        let fake_systemctl = r#"#!/bin/sh
echo "$*" >>"$CALLS"
case "$*" in
  *ControlGroup*) echo "$CGROUP" ;;
  *ManagedOOMMemoryPressureLimit*) echo "$LIMIT" ;;
  *ManagedOOMMemoryPressureDurationUSec*) echo "$DURATION" ;;
  *ManagedOOMMemoryPressure\ *) echo "$MODE" ;;
esac
"#;
        std::fs::write(&systemctl, fake_systemctl).expect("write systemctl");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755))
                .expect("chmod systemctl");
        }
        let path_env = format!("{}:/usr/bin:/bin", shell_path(root.path()));
        let calls_env = shell_path(&calls);
        let output = Command::new(shell_program())
            .args(["-c", RESTORE_OOMD_WATCH_SCRIPT])
            .env("PATH", path_env)
            .env("CALLS", calls_env)
            .env("CGROUP", cgroup)
            .env("MODE", mode)
            .env("LIMIT", limit)
            .env("DURATION", duration)
            .output()
            .expect("spawn sh");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        assert_eq!(output.status.code(), Some(0));
        let calls_text = std::fs::read_to_string(&calls).expect("read calls");
        let set_property = calls_text
            .lines()
            .find(|call| call.contains("set-property"));
        assert_eq!(set_property, expected);
    }

    const USER_SERVICE: &str = "/user.slice/user-1001.slice/user@1001.service";

    #[test]
    fn mirrors_the_system_managers_kill_policy_onto_the_user_managers_root_slice() {
        run_script_case(
            USER_SERVICE,
            "kill",
            "4252017622",
            "",
            Some(
                "--user set-property --runtime -- -.slice ManagedOOMMemoryPressure=kill ManagedOOMMemoryPressureLimit=99.00%",
            ),
        );
    }

    #[test]
    fn omits_a_duration_systemd_reports_as_not_set() {
        run_script_case(
            USER_SERVICE,
            "kill",
            "4252017622",
            "[not set]",
            Some(
                "--user set-property --runtime -- -.slice ManagedOOMMemoryPressure=kill ManagedOOMMemoryPressureLimit=99.00%",
            ),
        );
    }

    #[test]
    fn keeps_a_custom_duration_and_an_unset_limit() {
        run_script_case(
            USER_SERVICE,
            "kill",
            "0",
            "20s",
            Some(
                "--user set-property --runtime -- -.slice ManagedOOMMemoryPressure=kill ManagedOOMMemoryPressureLimit=0.00% ManagedOOMMemoryPressureDurationSec=20s",
            ),
        );
    }

    #[test]
    fn leaves_the_slice_alone_when_oomd_is_not_told_to_kill() {
        run_script_case(USER_SERVICE, "auto", "0", "infinity", None);
    }

    #[test]
    fn leaves_the_slice_alone_outside_a_user_service() {
        run_script_case("/system.slice/foo.service", "kill", "0", "infinity", None);
    }
}
