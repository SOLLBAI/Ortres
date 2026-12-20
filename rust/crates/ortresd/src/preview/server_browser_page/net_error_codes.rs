use std::sync::LazyLock;

use regex::RegexBuilder;

pub const NET_ERROR_CODES: &[(&str, i32)] = &[
    ("ERR_FAILED", -2),
    ("ERR_TIMED_OUT", -7),
    ("ERR_CONNECTION_CLOSED", -100),
    ("ERR_CONNECTION_RESET", -101),
    ("ERR_CONNECTION_REFUSED", -102),
    ("ERR_NAME_NOT_RESOLVED", -105),
    ("ERR_INTERNET_DISCONNECTED", -106),
    ("ERR_ADDRESS_UNREACHABLE", -109),
    ("ERR_CERT_AUTHORITY_INVALID", -202),
    ("ERR_EMPTY_RESPONSE", -324),
];

static NET_ERROR_PATTERN: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    RegexBuilder::new(r"ERR_[A-Z\d_]+")
        .unicode(false)
        .build()
        .ok()
});

pub fn parse_net_error(error_text: &str) -> (String, i32) {
    let description = NET_ERROR_PATTERN
        .as_ref()
        .and_then(|pattern| pattern.find(error_text))
        .map_or(error_text, |matched| matched.as_str());
    let code = NET_ERROR_CODES
        .iter()
        .find_map(|(name, code)| (*name == description).then_some(*code))
        .unwrap_or(-2);
    (description.to_string(), code)
}

#[cfg(test)]
mod tests {
    use super::parse_net_error;

    #[test]
    fn reads_the_whole_error_name() {
        let cases = [
            (
                "net::ERR_CONNECTION_REFUSED",
                "ERR_CONNECTION_REFUSED",
                -102,
            ),
            (
                "page.goto: net::ERR_HTTP2_PROTOCOL_ERROR at https://localhost:5173/",
                "ERR_HTTP2_PROTOCOL_ERROR",
                -2,
            ),
            (
                "net::ERR_TLS13_DOWNGRADE_DETECTED",
                "ERR_TLS13_DOWNGRADE_DETECTED",
                -2,
            ),
        ];

        for (error_text, expected_description, expected_code) in cases {
            assert_eq!(
                parse_net_error(error_text),
                (expected_description.to_string(), expected_code)
            );
        }
    }
}
