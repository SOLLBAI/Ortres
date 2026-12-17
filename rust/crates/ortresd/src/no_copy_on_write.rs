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
        .args(["-f", "-c", "%t", target])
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
        let _ = run("chattr", &["+C".to_string(), directory.to_string()]).await;
    }
}

pub async fn is_no_copy_on_write(file: &str) -> bool {
    if !on_btrfs(file).await {
        return false;
    }
    let resolved = std::fs::canonicalize(file)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string());
    let Some(output) = run("lsattr", &["-d".to_string(), resolved]).await else {
        return false;
    };
    let trimmed = output.trim_start_matches(is_js_space);
    let first = trimmed.split(is_js_space).next().unwrap_or("");
    first.contains('C')
}
