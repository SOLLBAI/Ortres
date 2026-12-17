pub const DEV_PROXIED_PATH_PREFIXES: [&str; 5] = ["/api", "/oauth", "/.well-known", "/ws", "/mcp"];

pub fn is_dev_proxied_path(pathname: &str) -> bool {
    DEV_PROXIED_PATH_PREFIXES.iter().any(|prefix| {
        pathname == *prefix
            || pathname
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn recognises_dev_proxied_paths() {
        for path in ["/api", "/api/x", "/ws", "/.well-known/oauth", "/mcp/"] {
            assert!(is_dev_proxied_path(path), "{path}");
        }
        for path in ["/apix", "/", "/oauth2", "api"] {
            assert!(!is_dev_proxied_path(path), "{path}");
        }
    }
}
