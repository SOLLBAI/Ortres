#![allow(dead_code)]

//! No-copy-on-write helpers ported from `apps/server/src/noCopyOnWrite.ts`.

use tokio::process::Command;

const BTRFS_SUPER_MAGIC: u64 = 0x9123683e;

fn is_js_space(value: char) -> bool {
    matches!(
        value,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn stat_args(target: &str) -> Vec<&str> {
    vec!["-f", "-c", "%t", "--", target]
}

fn chattr_args(directory: &str) -> Vec<&str> {
    vec!["+C", "--", directory]
}

fn lsattr_args(file: &str) -> Vec<&str> {
    vec!["-d", "--", file]
}

async fn on_btrfs(target: &str) -> bool {
    if std::env::consts::OS != "linux" {
        return false;
    }
    let Ok(output) = Command::new("stat").args(stat_args(target)).output().await else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    u64::from_str_radix(text.trim(), 16).is_ok_and(|magic| magic == BTRFS_SUPER_MAGIC)
}

async fn run(command: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(command).args(args).output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub async fn mark_no_copy_on_write(directory: &str) {
    if on_btrfs(directory).await {
        let args = chattr_args(directory);
        let _ = run("chattr", &args).await;
    }
}

pub async fn is_no_copy_on_write(file: &str) -> bool {
    if !on_btrfs(file).await {
        return false;
    }
    let resolved = std::fs::canonicalize(file)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string());
    let args = lsattr_args(&resolved);
    let Some(output) = run("lsattr", &args).await else {
        return false;
    };
    let trimmed = output.trim_start_matches(is_js_space);
    let first = trimmed.split(is_js_space).next().unwrap_or("");
    first.contains('C')
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn dash_prefixed_paths_are_separated_from_options() {
        assert_eq!(stat_args("-data"), vec!["-f", "-c", "%t", "--", "-data"]);
        assert_eq!(chattr_args("-data"), vec!["+C", "--", "-data"]);
        assert_eq!(lsattr_args("-data"), vec!["-d", "--", "-data"]);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stat_accepts_dash_prefixed_relative_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("-data"), "test").expect("write -data");
        let output = Command::new("stat")
            .args(stat_args("-data"))
            .current_dir(dir.path())
            .output()
            .await
            .expect("run stat");
        assert!(
            output.status.success(),
            "stat must accept dash-prefixed path after --"
        );
    }

    #[test]
    fn is_js_space_matches_ecma_whitespace() {
        assert!(char::from_u32(0x85).unwrap().is_whitespace());
        assert!(!is_js_space('\u{85}'));
        assert!(is_js_space('\t'));
        assert!(is_js_space('\n'));
        assert!(is_js_space(' '));
        assert!(is_js_space('\u{FEFF}'));
    }
}
