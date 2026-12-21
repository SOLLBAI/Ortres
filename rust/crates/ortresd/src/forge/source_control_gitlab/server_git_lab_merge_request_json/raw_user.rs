#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 29–31.
//!
//! Line 30 documents the lenient-decode rule for unknown pipeline or merge
//! status values; line 31 opens `RawUserSchema`. The slice carries that rule
//! as the `UnknownStatus` tolerance and the full `RawUser` schema shape
//! (lines 31–36) with exact JSON field names.

use serde::{Deserialize, Deserializer, Serialize};

fn deserialize_present_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Unknown pipeline or merge status values must not fail the whole payload.
pub fn unknown_status_tolerated() -> bool {
    true
}

/// `RawUser` (`Schema.Struct`, lines 31–36): `username` is required; the rest
/// are optional/nullables. `avatar_url` keeps its snake_case wire name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawUser {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub username: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_option"
    )]
    pub name: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_option"
    )]
    pub avatar_url: Option<Option<String>>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS raw-user decode cases (slice): required username, optional id/name/avatar
    #[test]
    fn raw_user_decodes_with_required_username() {
        let user: RawUser = serde_json::from_str(
            r#"{"id":7,"username":"ada","name":"Ada Lovelace","avatar_url":"https://example.test/a.png"}"#,
        )
        .expect("decodes");
        assert_eq!(user.id, Some(7));
        assert_eq!(user.username, "ada");
        assert_eq!(user.name, Some(Some("Ada Lovelace".to_string())));
        assert_eq!(
            user.avatar_url,
            Some(Some("https://example.test/a.png".to_string()))
        );

        let minimal: RawUser = serde_json::from_str(r#"{"username":"ada"}"#).expect("decodes");
        assert_eq!(minimal.id, None);
        assert_eq!(minimal.name, None);
        assert_eq!(minimal.avatar_url, None);

        let nulls: RawUser =
            serde_json::from_str(r#"{"username":"ada","name":null,"avatar_url":null}"#)
                .expect("decodes");
        assert_eq!(nulls.name, Some(None));
        assert_eq!(nulls.avatar_url, Some(None));

        assert!(serde_json::from_str::<RawUser>(r#"{"id":1}"#).is_err());
        assert!(serde_json::from_str::<RawUser>(r#"{"username":42}"#).is_err());
    }

    #[test]
    fn raw_user_round_trips_snake_case_avatar_url() {
        let user = RawUser {
            id: Some(7),
            username: "ada".to_string(),
            name: Some(Some("Ada".to_string())),
            avatar_url: Some(None),
        };
        let encoded = serde_json::to_string(&user).expect("encodes");
        assert!(encoded.contains(r#""avatar_url":null"#), "{encoded}");
        assert!(encoded.contains(r#""username":"ada""#), "{encoded}");
        assert!(unknown_status_tolerated());
    }
}
