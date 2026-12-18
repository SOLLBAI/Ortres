#![allow(dead_code)]

//! Webhook URL token redaction ported from
//! `apps/server/src/scheduledTasks/webhookUrlToken.ts`.

pub const WITHHELD: &str = "[withheld]";

fn is_hex_lower(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

fn is_id_char(b: u8) -> bool {
    if b == b'/' || b == b'"' || b == b'\'' || b == b'\\' {
        return false;
    }
    if b.is_ascii_whitespace() {
        return false;
    }
    true
}

fn is_token_char(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')
}

pub fn without_webhook_url_token(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'/' {
            if let Some(pos) = bytes[i..].iter().position(|&c| c == b'/') {
                out.push_str(&text[i..i + pos]);
                i += pos;
            } else {
                out.push_str(&text[i..]);
                break;
            }
            continue;
        }
        if let Some(m) = try_match_v1(bytes, i) {
            out.push_str(&text[i..m.prefix_end]);
            out.push_str(WITHHELD);
            i = m.token_end;
            continue;
        }
        if let Some(m) = try_match_api(bytes, i) {
            out.push_str(&text[i..m.prefix_end]);
            out.push_str(WITHHELD);
            i = m.token_end;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or('/');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

struct Match {
    prefix_end: usize,
    token_end: usize,
}

fn try_match_v1(bytes: &[u8], start: usize) -> Option<Match> {
    let need = b"/v1/hooks/";
    if bytes.len() < start + need.len() + 16 + 1 {
        return None;
    }
    if &bytes[start..start + need.len()] != need {
        return None;
    }
    let mut p = start + need.len();
    if !bytes[p..p + 16].iter().all(|&b| is_hex_lower(b)) {
        return None;
    }
    p += 16;
    if bytes.get(p) != Some(&b'/') {
        return None;
    }
    p += 1;
    let id_start = p;
    while p < bytes.len() && is_id_char(bytes[p]) {
        p += 1;
    }
    if p == id_start {
        return None;
    }
    if bytes.get(p) != Some(&b'/') {
        return None;
    }
    p += 1;
    let token_start = p;
    while p < bytes.len() && is_token_char(bytes[p]) {
        p += 1;
    }
    if p == token_start {
        return None;
    }
    Some(Match {
        prefix_end: token_start,
        token_end: p,
    })
}

fn try_match_api(bytes: &[u8], start: usize) -> Option<Match> {
    let need = b"/api/hooks/";
    if bytes.len() < start + need.len() + 1 {
        return None;
    }
    if &bytes[start..start + need.len()] != need {
        return None;
    }
    let mut p = start + need.len();
    let id_start = p;
    while p < bytes.len() && is_id_char(bytes[p]) {
        p += 1;
    }
    if p == id_start {
        return None;
    }
    if bytes.get(p) != Some(&b'/') {
        return None;
    }
    p += 1;
    let token_start = p;
    while p < bytes.len() && is_token_char(bytes[p]) {
        p += 1;
    }
    if p == token_start {
        return None;
    }
    Some(Match {
        prefix_end: token_start,
        token_end: p,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn withholds_v1_token() {
        let input = "/v1/hooks/0123456789abcdef/my-hook/abc123TOKEN";
        let expected = "/v1/hooks/0123456789abcdef/my-hook/[withheld]";
        assert_eq!(without_webhook_url_token(input), expected);
    }

    #[test]
    fn withholds_api_token() {
        let input = "/api/hooks/my-hook/SECRET_token-123";
        let expected = "/api/hooks/my-hook/[withheld]";
        assert_eq!(without_webhook_url_token(input), expected);
    }

    #[test]
    fn leaves_non_matching() {
        let input = "/v1/hooks/short/my-hook/token and /api/hooks/";
        assert_eq!(without_webhook_url_token(input), input);
    }

    #[test]
    fn multiple_tokens() {
        let input =
            "url /v1/hooks/aaaaaaaaaaaaaaaa/id-one/tokOne and /api/hooks/id-two/tok_two end";
        let expected =
            "url /v1/hooks/aaaaaaaaaaaaaaaa/id-one/[withheld] and /api/hooks/id-two/[withheld] end";
        assert_eq!(without_webhook_url_token(input), expected);
    }

    #[test]
    fn rejects_invalid_id_chars() {
        let input = "/api/hooks/bad\"id/token";
        assert_eq!(without_webhook_url_token(input), input);
    }

    #[test]
    fn token_stops_at_non_token_char() {
        let input = "/api/hooks/myid/abc123\"rest";
        let expected = "/api/hooks/myid/[withheld]\"rest";
        assert_eq!(without_webhook_url_token(input), expected);
    }

    #[test]
    fn withheld_constant_value() {
        assert_eq!(WITHHELD, "[withheld]");
    }
}
