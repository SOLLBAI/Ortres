#![allow(dead_code)]
//! Port of `packages/shared/src/preview.ts`.

use std::fmt;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use regex::Regex;
use url::Url;

use crate::host_classification::{
    is_local_loopback_host, is_private_network_host, is_wildcard_host, normalize_hostname,
};
use crate::js_text::js_trim;

const TAB_ID_PREFIX: &str = "tab_";
static NEXT_PREVIEW_TAB_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_owned();
    }
    let mut buffer = Vec::new();
    while value > 0 {
        buffer.push(DIGITS[(value % 36) as usize]);
        value /= 36;
    }
    buffer.reverse();
    String::from_utf8_lossy(&buffer).into_owned()
}

pub fn new_preview_tab_id() -> String {
    let sequence = NEXT_PREVIEW_TAB_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1;
    format!("{TAB_ID_PREFIX}{}", base36(sequence))
}

pub fn preview_pdf_asset_url(raw_url: &str, http_base_url: Option<&str>) -> Option<String> {
    let http_base_url = http_base_url?;
    let url = Url::parse(raw_url).ok()?;
    let base = Url::parse(http_base_url).ok()?;
    if (url.scheme() != "http" && url.scheme() != "https")
        || !url.path().starts_with("/api/assets/")
        || !url.path().to_ascii_lowercase().ends_with(".pdf")
    {
        return None;
    }
    let same_origin = url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default();
    let host = url.host_str().unwrap_or("");
    if !same_origin && !is_local_loopback_host(host) && host != "0.0.0.0" {
        return None;
    }
    let relative = format!(
        "{}{}{}",
        url.path(),
        url.query().map(|q| format!("?{q}")).unwrap_or_default(),
        url.fragment().map(|f| format!("#{f}")).unwrap_or_default()
    );
    base.join(&relative).ok().map(|joined| joined.to_string())
}

pub const LOOPBACK_HOSTS: [&str; 4] = ["localhost", "127.0.0.1", "0.0.0.0", "::1"];
pub const LSOF_LOCAL_HOST_TOKENS: [&str; 7] = [
    "localhost",
    "127.0.0.1",
    "0.0.0.0",
    "::1",
    "*",
    "[::]",
    "[::1]",
];
pub const LOOPBACK_PREFIX_PATTERN: &str =
    r"^(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\])(?::|/|$)";

pub fn is_loopback_host(host: &str) -> bool {
    LOOPBACK_HOSTS.contains(&host) || host == "[::1]"
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewUrlNormalizationError {
    pub input_length: usize,
    pub reason: &'static str,
    pub protocol: Option<String>,
    pub cause: Option<String>,
}

impl PreviewUrlNormalizationError {
    pub fn message(&self) -> String {
        let protocol = match &self.protocol {
            Some(protocol) => format!(": {protocol}"),
            None => String::new(),
        };
        format!(
            "Invalid preview URL ({}{protocol}; input length {}). Use an http(s) URL or a schemeless host such as localhost:5173. With preview_open, omit url when creating a new tab to open a blank tab.",
            self.reason, self.input_length
        )
    }
}

impl fmt::Display for PreviewUrlNormalizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PreviewUrlNormalizationError {}

pub fn is_preview_url_normalization_error(_error: &PreviewUrlNormalizationError) -> bool {
    true
}

fn is_scheme_start(character: char) -> bool {
    character.is_ascii_alphabetic()
}

fn is_scheme_continuation(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '+' | '.' | '-')
}

pub fn preview_url_protocol(raw_url: &str) -> Option<String> {
    let mut characters = raw_url.char_indices();
    let (_, first) = characters.next()?;
    if !is_scheme_start(first) {
        return None;
    }
    for (index, character) in characters {
        if character == ':' {
            return Some(format!("{}:", raw_url[..index].to_ascii_lowercase()));
        }
        if !is_scheme_continuation(character) {
            return None;
        }
    }
    None
}

const LOCALHOST_NAME_PATTERN: &str = r"^(?:[a-z\d](?:[a-z\d-]*[a-z\d])?\.)*localhost\.?$";
pub const ADDRESS_HOST_PATTERN: &str =
    r"^(?:(?:[a-z\d](?:[a-z\d-]*[a-z\d])?\.)*localhost\.?|\d{1,3}(?:\.\d{1,3}){3}|\[[\da-f:.]+\])$";
pub const BARE_HOST_PORT_PATTERN: &str = r"^[^/?#:@]+:\d+(?:[/?#]|$)";
pub const URL_SCHEME_WITH_AUTHORITY_PATTERN: &str = r"^(?:[a-z][a-z\d+.-]*://|https?:/)";
const PROTOCOL_RELATIVE_AUTHORITY_PATTERN: &str = r"^//[^/?#\\\s]";
const BARE_EMAIL_PATTERN: &str = r"^[^\s@:/?#\\]+@(?:[^\s@:/?#\\.]+\.)+\p{L}[^\s@:/?#\\.]*\.?$";
const BARE_PACKAGE_VERSION_PATTERN: &str =
    r"^[a-z\d-][a-z\d._-]*@v?\d+\.\d+(?:\.\d+)?(?:[-+][a-z\d.+-]+)?$";
const BARE_VERSION_PATTERN: &str = r"^(?:\d+\.){1,2}\d[^\s@:/?#\\.]*\.?$";
const TAGGED_VERSION_PATTERN: &str = r"^(?:[a-z][a-z\d-]*-)?v?(?:\d+\.){1,2}\d[a-z\d]*(?:-[a-z\d-]+(?:\.\d[a-z\d-]*)*)?(?:\+[a-z\d.-]+)?\.?$";
const SPACED_LOCAL_ADDRESS_PATTERN: &str = r"^([^/?#:@]+|\[[^/?#@]+\])(:\d+)?[/?#]";
pub const KNOWN_NON_WEB_SCHEMES: [&str; 14] = [
    "about:",
    "blob:",
    "chrome:",
    "data:",
    "file:",
    "ftp:",
    "javascript:",
    "mailto:",
    "sms:",
    "ssh:",
    "tel:",
    "view-source:",
    "ws:",
    "wss:",
];
pub const BROWSER_SEARCH_URL_TEMPLATES: [(&str, &str); 6] = [
    ("duckduckgo", "https://duckduckgo.com/?q=%s"),
    ("google", "https://www.google.com/search?q=%s"),
    ("bing", "https://www.bing.com/search?q=%s"),
    ("brave", "https://search.brave.com/search?q=%s"),
    ("kagi", "https://kagi.com/search?q=%s"),
    ("ecosia", "https://www.ecosia.org/search?q=%s"),
];

fn regex(pattern: &str, unicode: bool) -> Regex {
    let pattern = if unicode {
        pattern.to_owned()
    } else {
        format!("(?i){pattern}")
    };
    match Regex::new(&pattern) {
        Ok(regex) => regex,
        Err(_) => match Regex::new("$^") {
            Ok(regex) => regex,
            Err(_) => std::process::abort(),
        },
    }
}

fn case_insensitive(pattern: &str) -> Regex {
    regex(pattern, false)
}

fn local_host_pattern_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(LOCALHOST_NAME_PATTERN, false));
    &REGEX
}

fn protocol_relative_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> =
        LazyLock::new(|| regex(PROTOCOL_RELATIVE_AUTHORITY_PATTERN, true));
    &REGEX
}

fn spaced_local_address_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(SPACED_LOCAL_ADDRESS_PATTERN, true));
    &REGEX
}

fn bare_email_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(BARE_EMAIL_PATTERN, true));
    &REGEX
}

fn bare_package_version_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(BARE_PACKAGE_VERSION_PATTERN, false));
    &REGEX
}

fn bare_version_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(BARE_VERSION_PATTERN, true));
    &REGEX
}

fn tagged_version_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(TAGGED_VERSION_PATTERN, false));
    &REGEX
}

fn wildcard_version_host_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| regex(r"^0(?:\.\d+){3}$", true));
    &REGEX
}

fn loopback_prefix_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| case_insensitive(LOOPBACK_PREFIX_PATTERN));
    &REGEX
}

fn address_host_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| case_insensitive(ADDRESS_HOST_PATTERN));
    &REGEX
}

fn bare_host_port_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(BARE_HOST_PORT_PATTERN).unwrap_or_else(|_| match Regex::new("$^") {
            Ok(r) => r,
            Err(_) => std::process::abort(),
        })
    });
    &REGEX
}

fn url_scheme_with_authority_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> =
        LazyLock::new(|| case_insensitive(URL_SCHEME_WITH_AUTHORITY_PATTERN));
    &REGEX
}

fn domain_regex() -> &'static Regex {
    static REGEX: LazyLock<Regex> = LazyLock::new(|| match Regex::new(r"^[^.]+(?:\.[^.]+)+\.?$") {
        Ok(regex) => regex,
        Err(_) => match Regex::new("$^") {
            Ok(regex) => regex,
            Err(_) => std::process::abort(),
        },
    });
    &REGEX
}

fn fill_search_url_template(template: &str, query: &str) -> String {
    template.replace("%s", &encode_uri_component(query))
}

fn search_template(engine: &str) -> Option<&'static str> {
    BROWSER_SEARCH_URL_TEMPLATES
        .iter()
        .find(|(name, _)| *name == engine)
        .map(|(_, template)| *template)
}

pub fn is_valid_search_url_template(template: &str) -> bool {
    if !template.contains("%s") {
        return false;
    }
    let authority = |url: &Url| {
        let host = match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            (None, _) => String::new(),
        };
        format!("{}:{}@{host}", url.username(), url.password().unwrap_or(""))
    };
    let Ok(url) = Url::parse(&fill_search_url_template(template, "a")) else {
        return false;
    };
    let Ok(other) = Url::parse(&fill_search_url_template(template, "b")) else {
        return false;
    };
    (url.scheme() == "http" || url.scheme() == "https") && authority(&url) == authority(&other)
}

pub fn resolve_search_url_template(
    browser_search_engine: &str,
    browser_custom_search_url: &str,
) -> String {
    if browser_search_engine != "custom" {
        return search_template(browser_search_engine)
            .unwrap_or("")
            .to_owned();
    }
    let custom = js_trim(browser_custom_search_url);
    if is_valid_search_url_template(custom) {
        custom.to_owned()
    } else {
        "https://duckduckgo.com/?q=%s".to_owned()
    }
}

fn strip_port(authority: &str) -> (String, bool) {
    if let Some(index) = authority.rfind(':') {
        let port = &authority[index + 1..];
        if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) {
            return (authority[..index].to_owned(), true);
        }
    }
    (authority.to_owned(), false)
}

pub fn resolve_address_bar_input(
    raw_input: &str,
    search_url_template: Option<&str>,
) -> Result<String, PreviewUrlNormalizationError> {
    let trimmed = js_trim(raw_input);
    if url_scheme_with_authority_regex().is_match(trimmed) || trimmed.is_empty() {
        return normalize_preview_url(trimmed);
    }
    let protocol_relative = protocol_relative_regex().is_match(trimmed);
    let address = if protocol_relative {
        &trimmed[2..]
    } else {
        trimmed
    };
    if address.chars().any(is_js_whitespace) {
        // Text with spaces is a search unless it starts with localhost (or a .localhost subdomain) or
        // an IP address and a port, then a path, query or fragment.
        if let Some(captures) = spaced_local_address_regex().captures(address)
            && let Some(host) = captures.get(1)
        {
            let host = host.as_str();
            let valid = if captures.get(2).is_some() {
                address_host_regex().is_match(host)
            } else {
                local_host_pattern_regex().is_match(host)
            };
            if valid && let Ok(normalized) = normalize_preview_url(trimmed) {
                return Ok(normalized);
            }
        }
    } else {
        let protocol = preview_url_protocol(trimmed);
        if let Some(protocol) = &protocol
            && (KNOWN_NON_WEB_SCHEMES.contains(&protocol.as_str())
                || !bare_host_port_regex().is_match(trimmed))
        {
            if protocol == "http:" || protocol == "https:" {
                return normalize_preview_url(trimmed);
            }
            if KNOWN_NON_WEB_SCHEMES.contains(&protocol.as_str()) {
                return Err(PreviewUrlNormalizationError {
                    input_length: js_length(raw_input),
                    reason: "unsupported-protocol",
                    protocol: Some(protocol.clone()),
                    cause: None,
                });
            }
            // An unknown prefix such as `std::vector` or `re:invent` is text, not a scheme.
            let template = search_url_template.unwrap_or("https://duckduckgo.com/?q=%s");
            return Ok(fill_search_url_template(template, trimmed));
        }
        let version = bare_version_regex().is_match(address)
            || tagged_version_regex().is_match(address)
            || bare_package_version_regex().is_match(address);
        if !protocol_relative && (version || bare_email_regex().is_match(address)) {
            let mut opens_directly = false;
            if let Ok(url) = Url::parse(&format!("https://{address}"))
                && let Some(hostname) = url.host_str()
            {
                let normalized = normalize_hostname(hostname);
                opens_directly = is_local_loopback_host(hostname)
                    || is_wildcard_host(Some(hostname))
                    || normalized.ends_with(".localhost")
                    || (version
                        && !wildcard_version_host_regex().is_match(hostname)
                        && is_private_network_host(hostname));
            }
            if !opens_directly {
                let template = search_url_template.unwrap_or("https://duckduckgo.com/?q=%s");
                return Ok(fill_search_url_template(template, trimmed));
            }
        }
        let authority = address.split(['/', '?', '#']).next().unwrap_or("");
        let without_user = match authority.split_once('@') {
            Some((_, rest)) => rest,
            None => authority,
        };
        let (host, has_port) = strip_port(without_user);
        if (has_port || address_host_regex().is_match(&host) || domain_regex().is_match(&host))
            && let Ok(normalized) = normalize_preview_url(trimmed)
        {
            return Ok(normalized);
        }
    }
    let template = search_url_template.unwrap_or("https://duckduckgo.com/?q=%s");
    Ok(fill_search_url_template(template, trimmed))
}

pub fn normalize_preview_url(raw_url: &str) -> Result<String, PreviewUrlNormalizationError> {
    let trimmed = js_trim(raw_url);
    let input_length = js_length(raw_url);
    if trimmed.is_empty() {
        return Err(PreviewUrlNormalizationError {
            input_length,
            reason: "empty",
            protocol: None,
            cause: None,
        });
    }
    let explicit_protocol = preview_url_protocol(trimmed);
    if let Some(protocol) = &explicit_protocol
        && KNOWN_NON_WEB_SCHEMES.contains(&protocol.as_str())
    {
        return Err(PreviewUrlNormalizationError {
            input_length,
            reason: "unsupported-protocol",
            protocol: Some(protocol.clone()),
            cause: None,
        });
    }
    let use_http = loopback_prefix_regex().is_match(trimmed);
    let has_explicit_scheme = url_scheme_with_authority_regex().is_match(trimmed)
        || (matches!(explicit_protocol.as_deref(), Some("http:" | "https:"))
            && !bare_host_port_regex().is_match(trimmed));
    let repaired = if has_explicit_scheme {
        explicit_protocol.as_deref().and_then(|protocol| {
            let scheme = protocol.trim_end_matches(':');
            let colon = trimmed.find(':')? + 1;
            let rest = &trimmed[colon..];
            (rest.starts_with('/') && !rest.starts_with("//"))
                .then(|| format!("{scheme}://{}", rest.trim_start_matches('/')))
        })
    } else {
        None
    };
    let candidate = if has_explicit_scheme {
        repaired.unwrap_or_else(|| trimmed.to_owned())
    } else {
        format!("{}://{trimmed}", if use_http { "http" } else { "https" })
    };
    let parsed = match Url::parse(&candidate) {
        Ok(url) => url,
        Err(error) => {
            return Err(PreviewUrlNormalizationError {
                input_length,
                reason: "parse",
                protocol: preview_url_protocol(&candidate),
                cause: Some(error.to_string()),
            });
        }
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(PreviewUrlNormalizationError {
            input_length,
            reason: "unsupported-protocol",
            protocol: Some(format!("{}:", parsed.scheme())),
            cause: None,
        });
    }
    let hostname = parsed.host_str().unwrap_or("");
    let loopback = is_local_loopback_host(hostname)
        || is_wildcard_host(Some(hostname))
        || normalize_hostname(hostname).ends_with(".localhost");
    if !has_explicit_scheme && !use_http && loopback {
        return Url::parse(&format!("http://{trimmed}"))
            .map(|url| url.to_string())
            .map_err(|error| PreviewUrlNormalizationError {
                input_length,
                reason: "parse",
                protocol: preview_url_protocol(&format!("http://{trimmed}")),
                cause: Some(error.to_string()),
            });
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn preview_pdf_asset_url_cases() {
        for base in [
            "http://localhost:6497",
            "https://host.tailnet.test",
            "https://environment.tunnel.test",
        ] {
            assert_eq!(
                preview_pdf_asset_url(
                    "http://127.0.0.1:14537/api/assets/signed-token/Study%20guide.PDF?revision=2#page=8",
                    Some(base),
                ),
                Some(format!(
                    "{base}/api/assets/signed-token/Study%20guide.PDF?revision=2#page=8"
                ))
            );
        }
        for url in [
            "http://localhost:6497/api/assets/token/index.html",
            "https://example.com/paper.pdf",
            "file:///api/assets/token/paper.pdf",
            "invalid",
        ] {
            assert_eq!(
                preview_pdf_asset_url(url, Some("https://environment.test")),
                None,
                "{url}"
            );
        }
        for host in [
            "another-environment.test",
            "127.0.0.2.example.com",
            "128.0.0.1",
        ] {
            let source = format!("https://{host}/api/assets/token/guide.pdf?revision=2#page=3");
            assert_eq!(
                preview_pdf_asset_url(&source, Some("https://environment.test")),
                None,
                "{host}"
            );
        }
        let source = "https://environment.test/api/assets/token/guide.pdf#page=2";
        assert_eq!(
            preview_pdf_asset_url(source, Some("https://environment.test")),
            Some(source.to_owned())
        );
        for host in ["127.0.0.2", "localhost.", "[::1]"] {
            let source =
                format!("http://{host}:14537/api/assets/token/guide.pdf?revision=2#page=3");
            assert_eq!(
                preview_pdf_asset_url(&source, Some("https://remote.test")),
                Some("https://remote.test/api/assets/token/guide.pdf?revision=2#page=3".to_owned()),
                "{host}"
            );
        }
        assert_eq!(
            preview_pdf_asset_url("https://example.com/a.pdf", None),
            None
        );
    }

    #[test]
    fn resolve_address_bar_input_cases() {
        for (input, expected) in [
            (
                "localhost:3000/?next=https://example.com",
                "http://localhost:3000/?next=https://example.com",
            ),
            (
                "127.0.0.1:3000/#https://example.com",
                "http://127.0.0.1:3000/#https://example.com",
            ),
        ] {
            assert_eq!(
                resolve_address_bar_input(input, None).expect(input),
                expected
            );
        }
        for (input, expected) in [
            ("localhost:5173", "http://localhost:5173/"),
            ("127.0.0.1:3000/path", "http://127.0.0.1:3000/path"),
            ("my-box.tailnet.ts.net", "https://my-box.tailnet.ts.net/"),
            ("cnn.com", "https://cnn.com/"),
            ("devbox:8080", "https://devbox:8080/"),
            (" https://example.com/a b ", "https://example.com/a%20b"),
            ("example.com:8080", "https://example.com:8080/"),
            ("[::1]:3000", "http://[::1]:3000/"),
            ("192.168.1.5:3000", "https://192.168.1.5:3000/"),
            (
                "app.localhost:3000/my page",
                "http://app.localhost:3000/my%20page",
            ),
            ("http:/host", "http://host/"),
            ("10.0.1", "https://10.0.0.1/"),
        ] {
            assert_eq!(
                resolve_address_bar_input(input, None).expect(input),
                expected
            );
        }
        for (input, expected) in [
            ("weather", "https://duckduckgo.com/?q=weather"),
            (
                "how to center a div",
                "https://duckduckgo.com/?q=how%20to%20center%20a%20div",
            ),
            (
                "what is cnn.com",
                "https://duckduckgo.com/?q=what%20is%20cnn.com",
            ),
            (
                "what is https://example.com",
                "https://duckduckgo.com/?q=what%20is%20https%3A%2F%2Fexample.com",
            ),
            (
                "what is 10:30",
                "https://duckduckgo.com/?q=what%20is%2010%3A30",
            ),
            (
                "note: buy milk",
                "https://duckduckgo.com/?q=note%3A%20buy%20milk",
            ),
            ("3.14", "https://duckduckgo.com/?q=3.14"),
            (
                "lodash@4.17.21",
                "https://duckduckgo.com/?q=lodash%404.17.21",
            ),
            ("a@example.com", "https://duckduckgo.com/?q=a%40example.com"),
            ("std::vector", "https://duckduckgo.com/?q=std%3A%3Avector"),
            ("0.0.0.1", "https://duckduckgo.com/?q=0.0.0.1"),
            (
                "example.com/https://example.org",
                "https://duckduckgo.com/?q=example.com%2Fhttps%3A%2F%2Fexample.org",
            ),
        ] {
            assert_eq!(
                resolve_address_bar_input(input, None).expect(input),
                expected
            );
        }
        for input in [
            "  ",
            "ftp://example.com",
            "mailto:alice@example.com",
            "data:text/plain,hello",
            "ftp:21",
            "tel:5551234",
        ] {
            assert!(resolve_address_bar_input(input, None).is_err(), "{input}");
        }
        let google = resolve_search_url_template("google", "");
        assert_eq!(
            resolve_address_bar_input("how to center a div", Some(&google)).expect("google"),
            "https://www.google.com/search?q=how%20to%20center%20a%20div"
        );
        assert_eq!(
            resolve_address_bar_input("cnn.com", Some(&google)).expect("cnn"),
            "https://cnn.com/"
        );
        assert_eq!(
            resolve_address_bar_input("a&b", Some("https://search.example/?q=%s&lang=en"))
                .expect("custom"),
            "https://search.example/?q=a%26b&lang=en"
        );
    }

    #[test]
    fn resolve_search_url_template_cases() {
        assert_eq!(
            resolve_search_url_template("custom", " https://search.example/?q=%s "),
            "https://search.example/?q=%s"
        );
        for url in [
            "https://search.example/?q=",
            "javascript:alert('%s')",
            "https://%s.example.com/",
            "https://%s@search.example/?q=%s",
        ] {
            assert_eq!(
                resolve_search_url_template("custom", url),
                "https://duckduckgo.com/?q=%s",
                "{url}"
            );
        }
        assert_eq!(
            resolve_search_url_template("bing", ""),
            "https://www.bing.com/search?q=%s"
        );
    }

    #[test]
    fn normalize_preview_url_cases() {
        for (input, expected) in [
            ("127.0.0.2:3000/path", "http://127.0.0.2:3000/path"),
            (
                "127.255.255.254:443/path",
                "http://127.255.255.254:443/path",
            ),
            ("0x7f.0.0.2:3000", "http://127.0.0.2:3000/"),
            (
                "127.0.0.2.example.com:3000",
                "https://127.0.0.2.example.com:3000/",
            ),
            ("https://127.0.0.2:80/path", "https://127.0.0.2:80/path"),
        ] {
            assert_eq!(normalize_preview_url(input).expect(input), expected);
        }
        let about = normalize_preview_url("about:blank").expect_err("about");
        assert_eq!(about.reason, "unsupported-protocol");
        assert_eq!(about.protocol.as_deref(), Some("about:"));
        assert!(about.message().contains("http(s)"));
        assert!(about.message().contains("schemeless host"));
        assert!(
            about
                .message()
                .contains("preview_open, omit url when creating a new tab")
        );
        assert!(about.message().contains("blank tab"));

        let raw_url = "https://user:password@example.com:bad/path?access_token=secret#fragment";
        let error = normalize_preview_url(raw_url).expect_err("parse");
        assert_eq!(error.input_length, raw_url.len());
        assert_eq!(error.reason, "parse");
        assert_eq!(error.protocol.as_deref(), Some("https:"));
        assert!(error.cause.is_some());
        let message = error.message();
        for secret in ["user", "password", "access_token", "secret", "fragment"] {
            assert!(!message.contains(secret), "{secret} in {message}");
        }
        for (input, protocol) in [
            ("about:blank", "about:"),
            ("mailto:alice@example.com", "mailto:"),
            ("javascript:alert(1)", "javascript:"),
        ] {
            let error = normalize_preview_url(input).expect_err(input);
            assert_eq!(error.reason, "unsupported-protocol");
            assert_eq!(error.protocol.as_deref(), Some(protocol));
        }
        assert_eq!(
            normalize_preview_url("localhost:3000").expect("localhost"),
            "http://localhost:3000/"
        );
        assert_eq!(
            normalize_preview_url("devbox:8080").expect("devbox"),
            "https://devbox:8080/"
        );
    }

    #[test]
    fn misc_helpers() {
        assert_eq!(new_preview_tab_id(), "tab_1");
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("example.com"));
        assert_eq!(
            preview_url_protocol("HTTPS://example.com"),
            Some("https:".to_owned())
        );
        assert_eq!(
            preview_url_protocol("example.com/https://example.org"),
            None
        );
        assert!(is_preview_url_normalization_error(
            &normalize_preview_url("").expect_err("empty")
        ));
        assert!(is_valid_search_url_template("https://search.example/?q=%s"));
        assert!(!is_valid_search_url_template("https://search.example/?q="));
    }
}
