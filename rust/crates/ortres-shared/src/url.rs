#![allow(dead_code)]

//! URL parsing helper, ported from `packages/shared/src/url.ts`.

use url::Url;

/// `parseUrl`.
pub fn parse_url(value: &str, base: Option<&str>) -> Option<Url> {
    match base {
        Some(base) => {
            let base = Url::parse(base).ok()?;
            base.join(value).ok()
        }
        None => Url::parse(value).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_absolute_and_relative_urls_and_returns_none_on_failure() {
        assert_eq!(
            parse_url("https://example.com/a", None).map(|url| url.as_str().to_string()),
            Some("https://example.com/a".to_string())
        );
        assert_eq!(
            parse_url("/a", Some("https://example.com")).map(|url| url.as_str().to_string()),
            Some("https://example.com/a".to_string())
        );
        assert_eq!(parse_url("", None), None);
        assert_eq!(parse_url("/a", Some("")), None);
    }
}
