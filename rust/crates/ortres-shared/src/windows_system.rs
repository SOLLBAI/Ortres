/// `env` is a lookup of environment variables by exact name (`SystemRoot`, `SYSTEMROOT`, `windir`).
pub fn windows_system32_path(env: &dyn Fn(&str) -> Option<String>, executable: &str) -> String {
    let root = ["SystemRoot", "SYSTEMROOT", "windir"]
        .iter()
        .filter_map(|key| env(key))
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    format!("{root}\\System32\\{executable}")
}

pub fn windows_powershell_path(env: &dyn Fn(&str) -> Option<String>) -> String {
    windows_system32_path(env, "WindowsPowerShell\\v1.0\\powershell.exe")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let values: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key: &str| values.get(key).cloned()
    }

    #[test]
    fn finds_the_windows_system32_root_and_powershell() {
        assert_eq!(
            windows_system32_path(&env(&[]), "cmd.exe"),
            r#"C:\Windows\System32\cmd.exe"#
        );
        assert_eq!(
            windows_system32_path(&env(&[("SystemRoot", r"D:\Win")]), "cmd.exe"),
            r#"D:\Win\System32\cmd.exe"#
        );
        assert_eq!(
            windows_system32_path(&env(&[("SYSTEMROOT", r"E:\W")]), "cmd.exe"),
            r#"E:\W\System32\cmd.exe"#
        );
        assert_eq!(
            windows_system32_path(&env(&[("windir", r"F:\X")]), "cmd.exe"),
            r#"F:\X\System32\cmd.exe"#
        );
        assert_eq!(
            windows_system32_path(&env(&[("SystemRoot", ""), ("windir", r"G:\Y")]), "cmd.exe"),
            r#"G:\Y\System32\cmd.exe"#
        );
        assert_eq!(
            windows_system32_path(
                &env(&[("SystemRoot", "A"), ("SYSTEMROOT", "B"), ("windir", "C")]),
                "cmd.exe"
            ),
            r#"A\System32\cmd.exe"#
        );
        assert_eq!(
            windows_powershell_path(&env(&[])),
            r#"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"#
        );
    }
}
