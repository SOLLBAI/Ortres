//! The host of an SSH remote written without a user.

/// `USERLESS_SCP_SSH_REMOTE_PATTERN` in packages/shared/src/sourceControl.ts.
pub fn userless_scp_host(text: &str) -> Option<&str> {
    let (host, rest) = text.split_once(':')?;
    if host.len() < 2
        || host
            .chars()
            .any(|c| matches!(c, '@' | ':' | '/' | '\\') || c.is_whitespace())
        || rest.starts_with(':')
    {
        return None;
    }
    let path = rest.strip_prefix('/').unwrap_or(rest);
    let path = path.strip_suffix('/').unwrap_or(path);
    let valid = !path.is_empty()
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && !segment.chars().any(char::is_whitespace));
    valid.then_some(host)
}
