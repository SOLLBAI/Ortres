//! OAuth scope parsing and encoding, ported from `packages/shared/src/oauthScope.ts`.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("OAuth scopes must be non-empty, syntactically valid, and unique.")]
pub struct OAuthScopeEncodingError {
    pub scopes: Vec<String>,
    pub invalid_scopes: Vec<String>,
    pub duplicate_scopes: Vec<String>,
}

impl OAuthScopeEncodingError {
    pub fn message(&self) -> &'static str {
        "OAuth scopes must be non-empty, syntactically valid, and unique."
    }
}

fn is_scope_token(token: &str) -> bool {
    !token.is_empty()
        && token.chars().all(|character| {
            let code = character as u32;
            code == 0x21 || (0x23..=0x5b).contains(&code) || (0x5d..=0x7e).contains(&code)
        })
}

pub fn parse_oauth_scope(value: &str) -> Option<Vec<String>> {
    if value.is_empty() {
        return None;
    }
    let mut scopes = Vec::new();
    let mut seen = HashSet::new();
    for scope in value.split(' ') {
        if !is_scope_token(scope) {
            return None;
        }
        if seen.insert(scope) {
            scopes.push(scope.to_owned());
        }
    }
    Some(scopes)
}

pub fn encode_oauth_scope(scopes: &[String]) -> Result<String, OAuthScopeEncodingError> {
    let invalid_scopes: Vec<String> = scopes
        .iter()
        .filter(|scope| !is_scope_token(scope))
        .cloned()
        .collect();
    let mut seen = HashSet::new();
    let mut duplicate_scopes = Vec::new();
    for scope in scopes {
        if !seen.insert(scope) && !duplicate_scopes.contains(scope) {
            duplicate_scopes.push(scope.clone());
        }
    }
    if scopes.is_empty() || !invalid_scopes.is_empty() || !duplicate_scopes.is_empty() {
        return Err(OAuthScopeEncodingError {
            scopes: scopes.to_vec(),
            invalid_scopes,
            duplicate_scopes,
        });
    }
    Ok(scopes.join(" "))
}

pub fn oauth_scope_set_equals(value: &str, expected_scopes: &[String]) -> bool {
    let Some(scopes) = parse_oauth_scope(value) else {
        return false;
    };
    let expected: HashSet<&String> = expected_scopes.iter().collect();
    scopes.len() == expected.len() && scopes.iter().all(|scope| expected.contains(scope))
}

pub fn parse_allowed_oauth_scope(
    value: &str,
    allowed_scopes: &HashSet<String>,
) -> Option<Vec<String>> {
    let scopes = parse_oauth_scope(value)?;
    if scopes.iter().all(|scope| allowed_scopes.contains(scope)) {
        Some(scopes)
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_an_rfc_6749_space_delimited_scope_set_without_duplicating_permissions() {
        assert_eq!(
            parse_oauth_scope("orchestration:read access:write orchestration:read"),
            Some(strings(&["orchestration:read", "access:write"]))
        );
    }

    #[test]
    fn rejects_whitespace_that_is_not_the_sp_delimiter_or_introduces_empty_tokens() {
        assert_eq!(parse_oauth_scope("orchestration:read\taccess:write"), None);
        assert_eq!(parse_oauth_scope("orchestration:read  access:write"), None);
        assert_eq!(parse_oauth_scope(""), None);
    }

    #[test]
    fn encodes_and_restricts_requested_scopes_to_the_allowed_capability_set() {
        assert_eq!(
            encode_oauth_scope(&strings(&["orchestration:read", "access:write"])),
            Ok("orchestration:read access:write".to_owned())
        );
        let allowed: HashSet<String> = strings(&["orchestration:read", "access:write"])
            .into_iter()
            .collect();
        assert_eq!(
            parse_allowed_oauth_scope("orchestration:read access:write", &allowed),
            Some(strings(&["orchestration:read", "access:write"]))
        );
        assert_eq!(
            parse_allowed_oauth_scope("orchestration:read relay:write", &allowed),
            None
        );
    }

    #[test]
    fn rejects_empty_invalid_and_duplicate_scopes_when_encoding() {
        let empty = encode_oauth_scope(&[]).expect_err("empty scopes");
        assert_eq!(empty.scopes, Vec::<String>::new());
        assert_eq!(empty.invalid_scopes, Vec::<String>::new());
        assert_eq!(empty.duplicate_scopes, Vec::<String>::new());
        assert_eq!(
            empty.message(),
            "OAuth scopes must be non-empty, syntactically valid, and unique."
        );

        let invalid = encode_oauth_scope(&strings(&[
            "orchestration:read",
            "bad scope",
            "bad\"quote",
            "bad\\slash",
        ]))
        .expect_err("invalid scopes");
        assert_eq!(
            invalid.invalid_scopes,
            strings(&["bad scope", "bad\"quote", "bad\\slash"])
        );
        assert!(invalid.duplicate_scopes.is_empty());

        let duplicate =
            encode_oauth_scope(&strings(&["a", "b", "a", "b", "a"])).expect_err("duplicate scopes");
        assert!(duplicate.invalid_scopes.is_empty());
        assert_eq!(duplicate.duplicate_scopes, strings(&["a", "b"]));
    }

    #[test]
    fn compares_scope_sets_by_membership_and_length() {
        assert!(oauth_scope_set_equals(
            "access:write orchestration:read",
            &strings(&["orchestration:read", "access:write"])
        ));
        assert!(!oauth_scope_set_equals(
            "orchestration:read",
            &strings(&["orchestration:read", "access:write"])
        ));
        assert!(!oauth_scope_set_equals(
            "orchestration:read extra:scope",
            &strings(&["orchestration:read", "access:write"])
        ));
        assert!(!oauth_scope_set_equals(
            "",
            &strings(&["orchestration:read"])
        ));
    }
}
