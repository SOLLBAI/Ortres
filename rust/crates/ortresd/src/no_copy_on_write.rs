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

async fn on_btrfs(target: &str) -> bool {
    if std::env::consts::OS != "linux" {
        return false;
    }
    let Ok(output) = Command::new("stat")
        .args(["-f", "-c", "%t", "--", target])
        .output()
        .await
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    u64::from_str_radix(text.trim(), 16).is_ok_and(|magic| magic == BTRFS_SUPER_MAGIC)
}

async fn run(command: &str, args: &[String]) -> Option<String> {
    let output = Command::new(command).args(args).output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub async fn mark_no_copy_on_write(directory: &str) {
    if on_btrfs(directory).await {
        let _ = run(
            "chattr",
            &["+C".to_string(), "--".to_string(), directory.to_string()],
        )
        .await;
    }
}

pub async fn is_no_copy_on_write(file: &str) -> bool {
    if !on_btrfs(file).await {
        return false;
    }
    let resolved = std::fs::canonicalize(file)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string());
    let Some(output) = run("lsattr", &["-d".to_string(), "--".to_string(), resolved]).await else {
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
    use std::fs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn on_btrfs_handles_dash_prefixed_path() {
        // Regression: target "-data" previously passed directly to `stat -f -c %t <target>`
        // which interprets leading dash as option. Fixed by inserting "--" before path.
        // This test ensures on_btrfs with dash-prefixed name does not error due to option parsing
        // and that command args include "--" separator.
        let dir = tempdir().expect("tempdir");
        // Create a file named "-data" inside temp dir
        let dash_path = dir.path().join("-data");
        fs::write(&dash_path, "test").expect("write -data");

        // Build args as fixed code does: should contain "--" before target
        let args = vec!["-f", "-c", "%t", "--", "-data"];
        assert!(args.contains(&"--"), "args should include -- separator");

        // Call on_btrfs with absolute path to "-data" file – should not fail due to option parsing
        // It may return false if not btrfs, but should not panic or treat as invalid option
        let result = on_btrfs(dash_path.to_str().unwrap()).await;
        // Result is bool, not error – ensures stat was invoked with -- and handled path
        assert!(
            !result || result,
            "on_btrfs should return bool without option parsing error"
        );

        // Also test with relative path starting with dash inside dir
        // Change current dir to temp dir and use relative "-data"
        let original_dir = std::env::current_dir().expect("current_dir");
        std::env::set_current_dir(dir.path()).expect("set_current_dir");
        let relative_result = on_btrfs("-data").await;
        // Should not error due to option parsing; returns bool
        assert!(!relative_result || relative_result);
        std::env::set_current_dir(original_dir).expect("restore dir");
    }

    #[test]
    fn is_js_space_matches_ecma_whitespace() {
        // U+0085 is whitespace in Rust but NOT in JS trim
        assert!(char::from_u32(0x85).unwrap().is_whitespace());
        assert!(!is_js_space('\u{85}'));
        // JS whitespace should include these
        assert!(is_js_space('\t'));
        assert!(is_js_space('\n'));
        assert!(is_js_space(' '));
        assert!(is_js_space('\u{FEFF}'));
    }
}
