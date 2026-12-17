//! Host classification for local/tailnet/private/public decisions, ported from
//! `packages/shared/src/hostClassification.ts`.

use crate::js_text::js_trim;

const PRIVATE_FAVICON_TLDS: [&str; 12] = [
    ".alt",
    ".corp",
    ".example",
    ".home",
    ".internal",
    ".intranet",
    ".invalid",
    ".lan",
    ".localdomain",
    ".onion",
    ".private",
    ".test",
];
const INTERNAL_HOST_LABELS: [&str; 3] = ["corp", "internal", "intranet"];

pub fn normalize_hostname(host: &str) -> String {
    let lowered = host.to_lowercase();
    let without_leading = lowered.strip_prefix('[').unwrap_or(&lowered);
    let without_trailing = without_leading.strip_suffix(']').unwrap_or(without_leading);
    without_trailing.trim_end_matches('.').to_string()
}

fn parse_number_part(part: &str) -> Option<f64> {
    let trimmed = js_trim(part);
    if trimmed.is_empty() {
        return Some(0.0);
    }
    if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
        let digits = trimmed.get(2..).unwrap_or("");
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let value = u64::from_str_radix(digits, 16).ok()?;
        return Some(value as f64);
    }
    if trimmed.starts_with("0o") || trimmed.starts_with("0O") {
        let digits = trimmed.get(2..).unwrap_or("");
        if digits.is_empty() || !digits.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
            return None;
        }
        let value = u64::from_str_radix(digits, 8).ok()?;
        return Some(value as f64);
    }
    if trimmed.starts_with("0b") || trimmed.starts_with("0B") {
        let digits = trimmed.get(2..).unwrap_or("");
        if digits.is_empty() || !digits.bytes().all(|byte| byte == b'0' || byte == b'1') {
            return None;
        }
        let value = u64::from_str_radix(digits, 2).ok()?;
        return Some(value as f64);
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0_usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let digit_start = index;
    while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
        index += 1;
    }
    if index == digit_start {
        return None;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let exponent_start = index;
        while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
            index += 1;
        }
        if index == exponent_start {
            return None;
        }
    }
    if index != bytes.len() {
        return None;
    }
    trimmed.parse::<f64>().ok()
}

fn parse_ipv4_parts(part: &str) -> Option<u32> {
    let value = parse_number_part(part)?;
    if !value.is_finite() || value.fract() != 0.0 || !(0.0..=255.0).contains(&value) {
        return None;
    }
    Some(value as u32)
}

fn parse_ipv4_address(host: &str) -> Option<[u32; 4]> {
    let normalized = normalize_hostname(host);
    let parts: Vec<&str> = normalized.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let first = parse_ipv4_parts(parts.first()?)?;
    let second = parse_ipv4_parts(parts.get(1)?)?;
    let third = parse_ipv4_parts(parts.get(2)?)?;
    let fourth = parse_ipv4_parts(parts.get(3)?)?;
    Some([first, second, third, fourth])
}

fn is_hex_hextet(part: &str) -> bool {
    let bytes = part.as_bytes();
    (1..=4).contains(&bytes.len())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

fn parse_ipv4_mapped_ipv6_address(host: &str) -> Option<[u32; 4]> {
    let normalized = normalize_hostname(host);
    let suffix = normalized.strip_prefix("::ffff:")?;
    if let Some(dotted) = parse_ipv4_address(suffix) {
        return Some(dotted);
    }
    let hextets: Vec<&str> = suffix.split(':').collect();
    if hextets.len() != 2 || !hextets.iter().all(|part| is_hex_hextet(part)) {
        return None;
    }
    let high = u32::from_str_radix(hextets.first()?, 16).ok()?;
    let low = u32::from_str_radix(hextets.get(1)?, 16).ok()?;
    Some([high >> 8, high & 0xff, low >> 8, low & 0xff])
}

fn parse_ipv6_address(host: &str) -> Option<[u32; 8]> {
    let normalized = normalize_hostname(host);
    if !normalized.contains(':') {
        return None;
    }
    let halves: Vec<&str> = normalized.split("::").collect();
    if halves.len() > 2 {
        return None;
    }
    let head: Vec<&str> = match halves.first() {
        Some(half) if !half.is_empty() => half.split(':').collect(),
        _ => Vec::new(),
    };
    let tail: Vec<&str> = match halves.get(1) {
        Some(half) if !half.is_empty() => half.split(':').collect(),
        _ => Vec::new(),
    };
    if head
        .iter()
        .chain(tail.iter())
        .any(|part| !is_hex_hextet(part))
    {
        return None;
    }
    let total = head.len() + tail.len();
    let missing = 8_i32.checked_sub(i32::try_from(total).ok()?)?;
    if (halves.len() == 1 && missing != 0) || (halves.len() == 2 && missing < 1) {
        return None;
    }
    let missing = usize::try_from(missing).ok()?;
    let mut address = [0_u32; 8];
    for (index, part) in head
        .iter()
        .copied()
        .chain(std::iter::repeat_n("0", missing))
        .chain(tail.iter().copied())
        .enumerate()
    {
        let value = u32::from_str_radix(part, 16).ok()?;
        if let Some(slot) = address.get_mut(index) {
            *slot = value;
        }
    }
    Some(address)
}

fn ipv6_prefix_matches(address: &[u32; 8], prefix: &[u32; 8], prefix_length: u32) -> bool {
    let full_hextets = (prefix_length / 16) as usize;
    for index in 0..full_hextets {
        if address.get(index) != prefix.get(index) {
            return false;
        }
    }
    let remaining_bits = prefix_length % 16;
    if remaining_bits == 0 {
        return true;
    }
    let mask = (0xffff_u32 << (16 - remaining_bits)) & 0xffff;
    let address_part = address.get(full_hextets).copied().unwrap_or(0);
    let prefix_part = prefix.get(full_hextets).copied().unwrap_or(0);
    (address_part & mask) == (prefix_part & mask)
}

fn is_private_ipv4_address(parts: &[u32; 4]) -> bool {
    let [first, second, _, _] = *parts;
    first == 0
        || first == 10
        || first == 127
        || (first == 100 && (64..=127).contains(&second))
        || (first == 172 && (16..=31).contains(&second))
        || (first == 192 && second == 168)
        || (first == 169 && second == 254)
        || (first == 198 && (18..=19).contains(&second))
}

fn is_special_purpose_ipv4_address(parts: &[u32; 4]) -> bool {
    let [first, second, third, _] = *parts;
    is_private_ipv4_address(parts)
        || first >= 224
        || (first == 192 && second == 0 && third == 0)
        || (first == 192 && second == 0 && third == 2)
        || (first == 192 && second == 88 && third == 99)
        || (first == 198 && second == 51 && third == 100)
        || (first == 203 && second == 0 && third == 113)
}

pub fn is_local_loopback_host(host: &str) -> bool {
    let normalized = normalize_hostname(host);
    if normalized == "localhost" || normalized == "::1" {
        return true;
    }
    parse_ipv4_address(&normalized).is_some_and(|parts| parts.first() == Some(&127))
}

/// MagicDNS or fd7a:115c:a1e0::/48 identifies Tailscale; shared 100.64.0.0/10 addresses alone do not.
pub fn is_tailnet_host(host: &str) -> bool {
    let normalized = normalize_hostname(host);
    if normalized.ends_with(".ts.net") {
        return true;
    }
    parse_ipv6_address(&normalized).is_some_and(|address| {
        ipv6_prefix_matches(&address, &[0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0], 48)
    })
}

pub fn is_shared_address_space_host(host: &str) -> bool {
    parse_ipv4_address(host).is_some_and(|parts| {
        let [first, second, _, _] = parts;
        first == 100 && (64..=127).contains(&second)
    })
}

pub fn is_private_network_host(host: &str) -> bool {
    let normalized = normalize_hostname(host);
    if normalized == "::"
        || is_local_loopback_host(&normalized)
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized == "home.arpa"
        || normalized.ends_with(".home.arpa")
        || (!normalized.contains('.') && !normalized.contains(':'))
    {
        return true;
    }
    if normalized.ends_with(".ts.net") {
        return true;
    }
    if let Some(parts) =
        parse_ipv4_address(&normalized).or_else(|| parse_ipv4_mapped_ipv6_address(&normalized))
    {
        return is_private_ipv4_address(&parts);
    }
    let first_ipv6_token = normalized.split(':').next().unwrap_or("");
    if !normalized.contains(':') || !is_hex_hextet(first_ipv6_token) {
        return false;
    }
    let Some(first_ipv6_hextet) = u32::from_str_radix(first_ipv6_token, 16).ok() else {
        return false;
    };
    (first_ipv6_hextet & 0xfe00) == 0xfc00 || (first_ipv6_hextet & 0xffc0) == 0xfe80
}

pub fn is_public_favicon_host(host: &str) -> bool {
    // One trailing DNS dot is valid; repeated dots can conceal legacy numeric addresses.
    if host.ends_with("..") {
        return false;
    }
    let normalized = normalize_hostname(host);
    if is_private_network_host(&normalized) {
        return false;
    }
    if PRIVATE_FAVICON_TLDS.iter().any(|suffix| {
        let bare = suffix.strip_prefix('.').unwrap_or(suffix);
        normalized == bare || normalized.ends_with(suffix)
    }) {
        return false;
    }
    // Public domains can contain internal service labels; keep them off third-party requests.
    if normalized
        .split('.')
        .any(|label| INTERNAL_HOST_LABELS.contains(&label))
    {
        return false;
    }
    if let Some(ipv4) =
        parse_ipv4_address(&normalized).or_else(|| parse_ipv4_mapped_ipv6_address(&normalized))
    {
        return !is_special_purpose_ipv4_address(&ipv4);
    }
    if !normalized.contains(':') {
        return true;
    }
    let Some(ipv6) = parse_ipv6_address(&normalized) else {
        return false;
    };
    if ipv6_prefix_matches(&ipv6, &[0x0064, 0xff9b, 0, 0, 0, 0, 0, 0], 96) {
        let high = ipv6.get(6).copied().unwrap_or(0);
        let low = ipv6.get(7).copied().unwrap_or(0);
        let embedded = [high >> 8, high & 0xff, low >> 8, low & 0xff];
        return !is_special_purpose_ipv4_address(&embedded);
    }
    let first = ipv6.first().copied().unwrap_or(0);
    if (first & 0xe000) != 0x2000 {
        return false;
    }
    if ipv6_prefix_matches(&ipv6, &[0x2001, 0, 0, 0, 0, 0, 0, 0], 23) {
        let second = ipv6.get(1).copied().unwrap_or(0);
        let last = ipv6.get(7).copied().unwrap_or(0);
        let middle_zero = (2..7).all(|index| ipv6.get(index) == Some(&0));
        let public_protocol_assignment = (second == 1 && middle_zero && (1..=3).contains(&last))
            || ipv6_prefix_matches(&ipv6, &[0x2001, 3, 0, 0, 0, 0, 0, 0], 32)
            || ipv6_prefix_matches(&ipv6, &[0x2001, 4, 0x0112, 0, 0, 0, 0, 0], 48)
            || ipv6_prefix_matches(&ipv6, &[0x2001, 0x20, 0, 0, 0, 0, 0, 0], 28)
            || ipv6_prefix_matches(&ipv6, &[0x2001, 0x30, 0, 0, 0, 0, 0, 0], 28);
        return public_protocol_assignment;
    }
    if ipv6_prefix_matches(&ipv6, &[0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32) {
        return false;
    }
    if ipv6_prefix_matches(&ipv6, &[0x2002, 0, 0, 0, 0, 0, 0, 0], 16) {
        return false;
    }
    let second = ipv6.get(1).copied().unwrap_or(0);
    !(first == 0x3fff && (second & 0xf000) == 0)
}

pub fn is_wildcard_host(host: Option<&str>) -> bool {
    matches!(host, Some("0.0.0.0" | "::" | "[::]"))
}

/// An unset, loopback, or wildcard bind host shares the port that `localhost` clients reach.
pub fn listens_on_loopback(host: Option<&str>) -> bool {
    match host {
        None => true,
        Some("") => true,
        Some(host) => is_wildcard_host(Some(host)) || is_local_loopback_host(host),
    }
}

pub fn format_host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn classifies_hosts_like_typescript() {
        let rows: &[(&str, &str, bool, bool, bool, bool, bool)] = &[
            ("localhost", "localhost", true, false, false, true, false),
            ("LOCALHOST.", "localhost", true, false, false, true, false),
            ("127.0.0.1", "127.0.0.1", true, false, false, true, false),
            ("127.1.2.3", "127.1.2.3", true, false, false, true, false),
            ("[::1]", "::1", true, false, false, true, false),
            ("::1", "::1", true, false, false, true, false),
            ("10.1.2.3", "10.1.2.3", false, false, false, true, false),
            (
                "192.168.1.1",
                "192.168.1.1",
                false,
                false,
                false,
                true,
                false,
            ),
            ("172.16.0.1", "172.16.0.1", false, false, false, true, false),
            ("172.32.0.1", "172.32.0.1", false, false, false, false, true),
            ("100.64.0.1", "100.64.0.1", false, false, true, true, false),
            (
                "100.128.0.1",
                "100.128.0.1",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "169.254.1.1",
                "169.254.1.1",
                false,
                false,
                false,
                true,
                false,
            ),
            ("198.18.0.1", "198.18.0.1", false, false, false, true, false),
            ("8.8.8.8", "8.8.8.8", false, false, false, false, true),
            ("foo.ts.net", "foo.ts.net", false, true, false, true, false),
            (
                "fd7a:115c:a1e0::1",
                "fd7a:115c:a1e0::1",
                false,
                true,
                false,
                true,
                false,
            ),
            (
                "fd7a:115c:a1e1::1",
                "fd7a:115c:a1e1::1",
                false,
                false,
                false,
                true,
                false,
            ),
            (
                "[fd7a:115c:a1e0:ab12::1]",
                "fd7a:115c:a1e0:ab12::1",
                false,
                true,
                false,
                true,
                false,
            ),
            (
                "example.com",
                "example.com",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "example.com.",
                "example.com",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "example.com..",
                "example.com",
                false,
                false,
                false,
                false,
                false,
            ),
            ("myhost", "myhost", false, false, false, true, false),
            (
                "printer.local",
                "printer.local",
                false,
                false,
                false,
                true,
                false,
            ),
            (
                "x.localhost",
                "x.localhost",
                false,
                false,
                false,
                true,
                false,
            ),
            ("home.arpa", "home.arpa", false, false, false, true, false),
            (
                "a.home.arpa",
                "a.home.arpa",
                false,
                false,
                false,
                true,
                false,
            ),
            ("fe80::1", "fe80::1", false, false, false, true, false),
            ("fc00::1", "fc00::1", false, false, false, true, false),
            ("fd00::1", "fd00::1", false, false, false, true, false),
            (
                "2001:db8::1",
                "2001:db8::1",
                false,
                false,
                false,
                false,
                false,
            ),
            (
                "2606:4700::1111",
                "2606:4700::1111",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "::ffff:10.0.0.1",
                "::ffff:10.0.0.1",
                false,
                false,
                false,
                true,
                false,
            ),
            (
                "::ffff:8.8.8.8",
                "::ffff:8.8.8.8",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "::ffff:0a00:0001",
                "::ffff:0a00:0001",
                false,
                false,
                false,
                true,
                false,
            ),
            ("::", "::", false, false, false, true, false),
            ("0.0.0.0", "0.0.0.0", false, false, false, true, false),
            ("1.2.3", "1.2.3", false, false, false, false, true),
            ("1..2.3", "1..2.3", false, false, false, false, true),
            ("0x7f.0.0.1", "0x7f.0.0.1", true, false, false, true, false),
            (" 127.0.0.1", " 127.0.0.1", true, false, false, true, false),
            ("1e2.0.0.1", "1e2.0.0.1", false, false, false, false, true),
            ("224.0.0.1", "224.0.0.1", false, false, false, false, false),
            ("192.0.0.9", "192.0.0.9", false, false, false, false, false),
            ("192.0.2.1", "192.0.2.1", false, false, false, false, false),
            (
                "203.0.113.5",
                "203.0.113.5",
                false,
                false,
                false,
                false,
                false,
            ),
            (
                "api.internal.example.com",
                "api.internal.example.com",
                false,
                false,
                false,
                false,
                false,
            ),
            ("corp", "corp", false, false, false, true, false),
            ("x.corp", "x.corp", false, false, false, false, false),
            ("x.test", "x.test", false, false, false, false, false),
            ("test", "test", false, false, false, true, false),
            (
                "64:ff9b::808:808",
                "64:ff9b::808:808",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "64:ff9b::a00:1",
                "64:ff9b::a00:1",
                false,
                false,
                false,
                false,
                false,
            ),
            ("2001:1::1", "2001:1::1", false, false, false, false, true),
            ("2001:1::4", "2001:1::4", false, false, false, false, false),
            ("2001:3::1", "2001:3::1", false, false, false, false, true),
            ("2002::1", "2002::1", false, false, false, false, false),
            ("3fff::1", "3fff::1", false, false, false, false, false),
            (
                "3fff:1000::1",
                "3fff:1000::1",
                false,
                false,
                false,
                false,
                true,
            ),
            (
                "1:2:3:4:5:6:7:8:9",
                "1:2:3:4:5:6:7:8:9",
                false,
                false,
                false,
                false,
                false,
            ),
            ("1::2::3", "1::2::3", false, false, false, false, false),
            ("gggg::1", "gggg::1", false, false, false, false, false),
            ("2001:20::1", "2001:20::1", false, false, false, false, true),
            (
                "2001:4:112::1",
                "2001:4:112::1",
                false,
                false,
                false,
                false,
                true,
            ),
            ("2001:0::1", "2001:0::1", false, false, false, false, false),
            ("4000::1", "4000::1", false, false, false, false, false),
        ];
        for (host, normalized, loopback, tailnet, shared, private, public) in rows {
            assert_eq!(normalize_hostname(host), *normalized, "normalize {host}");
            assert_eq!(is_local_loopback_host(host), *loopback, "loopback {host}");
            assert_eq!(is_tailnet_host(host), *tailnet, "tailnet {host}");
            assert_eq!(is_shared_address_space_host(host), *shared, "shared {host}");
            assert_eq!(is_private_network_host(host), *private, "private {host}");
            assert_eq!(is_public_favicon_host(host), *public, "public {host}");
        }

        let numbers: &[(&str, bool, bool, bool)] = &[
            ("+127.0.0.1", true, true, false),
            ("-0.0.0.0", false, true, false),
            ("0o177.0.0.1", true, true, false),
            ("0b1111111.0.0.1", true, true, false),
            ("0X7F.0.0.1", true, true, false),
            ("25e1.0.0.1", false, false, false),
            ("1e-1.0.0.1", false, false, true),
            ("\u{a0}127.0.0.1", true, true, false),
            ("127.0.0.1\u{feff}", true, true, false),
            ("Infinity.0.0.1", false, false, true),
            ("127.0.0.", false, false, true),
            (".127.0.0", false, true, false),
            ("256.0.0.1", false, false, true),
            ("1_0.0.0.1", false, false, true),
            ("0x.0.0.1", false, false, true),
        ];
        for (host, loopback, private, public) in numbers {
            assert_eq!(is_local_loopback_host(host), *loopback, "loopback {host}");
            assert_eq!(is_private_network_host(host), *private, "private {host}");
            assert_eq!(is_public_favicon_host(host), *public, "public {host}");
        }
    }

    #[test]
    fn classifies_wildcard_and_loopback_listeners() {
        let cases: [(Option<&str>, bool, bool); 8] = [
            (None, false, true),
            (Some(""), false, true),
            (Some("0.0.0.0"), true, true),
            (Some("::"), true, true),
            (Some("[::]"), true, true),
            (Some("127.0.0.1"), false, true),
            (Some("localhost"), false, true),
            (Some("192.168.1.2"), false, false),
        ];
        for (host, wildcard, loopback) in cases {
            assert_eq!(is_wildcard_host(host), wildcard, "wildcard {host:?}");
            assert_eq!(listens_on_loopback(host), loopback, "loopback {host:?}");
        }
        assert_eq!(is_wildcard_host(Some("0.0.0.0.")), false);
    }

    #[test]
    fn formats_hosts_for_urls() {
        let cases = [
            ("::1", "[::1]"),
            ("[::1]", "[::1]"),
            ("example.com", "example.com"),
            ("fe80::1%eth0", "[fe80::1%eth0]"),
        ];
        for (host, expected) in cases {
            assert_eq!(format_host_for_url(host), expected, "{host}");
        }
    }
}
