use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopAppControlAddress {
    pub address: String,
    pub directory: Option<String>,
}

fn short_hash(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    let first12 = &digest[..12];
    first12.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn resolve_desktop_app_control_address(
    state_dir: &str,
    platform: &str,
    temp_dir: &str,
    user_id: Option<u32>,
    join_path: &dyn Fn(&[&str]) -> String,
) -> DesktopAppControlAddress {
    let hash = short_hash(state_dir);
    if platform == "win32" {
        return DesktopAppControlAddress {
            address: format!("\\\\.\\pipe\\t3code-app-{hash}"),
            directory: None,
        };
    }

    let user_key = match user_id {
        Some(id) => id.to_string(),
        None => hash[..12].to_owned(),
    };

    let mut directory = join_path(&[temp_dir, &format!("t3code-{user_key}")]);
    let mut address = join_path(&[&directory, &format!("{hash}.sock")]);
    let limit = if platform == "linux" { 107 } else { 103 };
    if address.len() > limit {
        directory = join_path(&["/tmp", &format!("t3code-{user_key}")]);
        address = join_path(&[&directory, &format!("{hash}.sock")]);
    }

    DesktopAppControlAddress {
        address,
        directory: Some(directory),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn posix_join(parts: &[&str]) -> String {
        let non_empty: Vec<&str> = parts.iter().filter(|p| !p.is_empty()).copied().collect();
        let joined = non_empty.join("/");
        let mut s = joined;
        while s.contains("//") {
            s = s.replace("//", "/");
        }
        s
    }

    #[test]
    fn table() {
        let long_temp = format!("/var/folders/ab/{}T/", "c".repeat(60));
        let cases = vec![
            (
                "C:\\Users\\u\\.t3\\userdata",
                "win32",
                "C:\\Temp",
                None,
                "\\\\.\\pipe\\t3code-app-e0880d6f41b3e67907ff3e00",
                None::<&str>,
            ),
            (
                "/s",
                "win32",
                "",
                Some(0),
                "\\\\.\\pipe\\t3code-app-8e295f312d7e62d4db0ad6d6",
                None,
            ),
            (
                "/home/u/.t3/userdata",
                "linux",
                "/tmp",
                Some(1000),
                "/tmp/t3code-1000/6fda6e2617f3377351c895ed.sock",
                Some("/tmp/t3code-1000"),
            ),
            (
                "/home/u/.t3/userdata",
                "linux",
                "/tmp",
                None,
                "/tmp/t3code-6fda6e2617f3/6fda6e2617f3377351c895ed.sock",
                Some("/tmp/t3code-6fda6e2617f3"),
            ),
            (
                "/Users/u/Library/Application Support/t3",
                "darwin",
                "/var/folders/ab/cd/T/",
                Some(501),
                "/var/folders/ab/cd/T/t3code-501/8e7d7a33fd0305fd8e256d5d.sock",
                Some("/var/folders/ab/cd/T/t3code-501"),
            ),
            (
                "/Users/u/Library/Application Support/t3",
                "darwin",
                long_temp.as_str(),
                Some(501),
                "/tmp/t3code-501/8e7d7a33fd0305fd8e256d5d.sock",
                Some("/tmp/t3code-501"),
            ),
        ];
        for (state_dir, platform, temp_dir, user_id, exp_addr, exp_dir) in cases {
            let res = resolve_desktop_app_control_address(
                state_dir,
                platform,
                temp_dir,
                user_id.map(|v| v as u32),
                &posix_join,
            );
            assert_eq!(
                res.address, exp_addr,
                "state_dir {} platform {} temp {}",
                state_dir, platform, temp_dir
            );
            assert_eq!(
                res.directory.as_deref(),
                exp_dir,
                "state_dir {} platform {}",
                state_dir,
                platform
            );
        }
    }

    #[test]
    fn length_limits() {
        let state_dir = "/s";
        let user_id = Some(0u32);
        let check = |platform: &str, temp: String, expected_dir: String| {
            let res = resolve_desktop_app_control_address(
                state_dir,
                platform,
                &temp,
                user_id,
                &posix_join,
            );
            assert_eq!(
                res.directory.unwrap(),
                expected_dir,
                "platform {} temp len {} temp {:?}",
                platform,
                temp.len(),
                temp
            );
        };
        check(
            "linux",
            format!("/{}", "a".repeat(67)),
            format!("/{}", "a".repeat(67)) + "/t3code-0",
        );
        check(
            "linux",
            format!("/{}", "a".repeat(68)),
            "/tmp/t3code-0".to_owned(),
        );
        check(
            "darwin",
            format!("/{}", "a".repeat(63)),
            format!("/{}", "a".repeat(63)) + "/t3code-0",
        );
        check(
            "darwin",
            format!("/{}", "a".repeat(64)),
            "/tmp/t3code-0".to_owned(),
        );
        check(
            "freebsd",
            format!("/{}", "a".repeat(63)),
            format!("/{}", "a".repeat(63)) + "/t3code-0",
        );
        check(
            "freebsd",
            format!("/{}", "a".repeat(64)),
            "/tmp/t3code-0".to_owned(),
        );
        check(
            "linux",
            format!("/{}{}", "é".repeat(33), "a"),
            format!("/{}{}", "é".repeat(33), "a") + "/t3code-0",
        );
        check(
            "linux",
            format!("/{}", "é".repeat(34)),
            "/tmp/t3code-0".to_owned(),
        );
    }
}
