#![allow(dead_code)]
//! Port of `apps/server/src/auth/ReusableDevAuth.ts` (`resolveReusableDevAuth`) and
//! `apps/server/src/auth/serverInternalPaths.ts` (`makeIsServerInternalPath`).
//!
//! The digest, session id and cookie name come from `ReusableDevAuth` in
//! `auth_session_tokens`, which already verifies session tokens; this file adds the TS
//! `credential` field and the config gate, so the logic exists once.

use std::path::Path;

use crate::auth_session_tokens::ReusableDevAuth;
use ortres_fs::metadata::{ServerDirs, is_server_internal_path};

/// `REUSABLE_DEV_SESSION_PREFIX`
#[allow(unused_imports)]
pub use crate::auth_session_tokens::REUSABLE_DEV_SESSION_PREFIX;

/// `REUSABLE_DEV_SESSION_EXPIRES_AT`: `DateTime.makeUnsafe("9999-12-31T23:59:59.999Z")`. The
/// database schema requires an expiry for a configured token with no normal session TTL.
pub const REUSABLE_DEV_SESSION_EXPIRES_AT: &str = "9999-12-31T23:59:59.999Z";

/// The value `resolveReusableDevAuth` returns: `credential`, `sessionId`, `cookieName`, `matches`.
/// No `Debug`: `credential` is a secret.
pub struct ResolvedReusableDevAuth {
    /// `Redacted.value(token)`
    pub credential: String,
    pub session_id: String,
    pub cookie_name: String,
    pub(crate) inner: ReusableDevAuth,
}

impl ResolvedReusableDevAuth {
    /// `matches`: constant-time comparison of SHA-256 digests.
    pub fn matches(&self, credential: &str) -> bool {
        self.inner.matches(credential)
    }
}

/// `resolveReusableDevAuth`. `dev_url` and `dev_auth_token` are `None` when the config leaves
/// them undefined; an empty token resolves to `None` as well.
pub fn resolve_reusable_dev_auth(
    mode: &str,
    dev_url: Option<&str>,
    dev_auth_token: Option<&str>,
) -> Option<ResolvedReusableDevAuth> {
    let inner = ReusableDevAuth::resolve(mode, dev_url.is_some(), dev_auth_token)?;
    let credential = dev_auth_token?.to_string();
    Some(ResolvedReusableDevAuth {
        credential,
        session_id: inner.session_id.clone(),
        cookie_name: inner.cookie_name.clone(),
        inner,
    })
}

/// `makeIsServerInternalPath`: whether a file is one of the server's own state files, which
/// client file reads must not serve.
pub fn make_is_server_internal_path(dirs: ServerDirs) -> impl Fn(&Path) -> bool {
    move |file| is_server_internal_path(file, &dirs)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn resolves_only_for_a_web_server_with_a_dev_url_and_a_non_empty_token() {
        assert!(
            resolve_reusable_dev_auth("desktop", Some("http://localhost:5173"), Some("t"))
                .is_none()
        );
        assert!(resolve_reusable_dev_auth("web", None, Some("t")).is_none());
        assert!(resolve_reusable_dev_auth("web", Some("http://localhost:5173"), None).is_none());
        assert!(
            resolve_reusable_dev_auth("web", Some("http://localhost:5173"), Some("")).is_none()
        );
        assert!(
            resolve_reusable_dev_auth("web", Some("http://localhost:5173"), Some("t")).is_some()
        );
    }

    #[test]
    fn session_and_cookie_derive_from_the_token_digest() {
        let auth =
            resolve_reusable_dev_auth("web", Some("http://localhost:5173"), Some("token")).unwrap();
        assert_eq!(auth.credential, "token");
        assert!(auth.session_id.starts_with(REUSABLE_DEV_SESSION_PREFIX));
        assert_eq!(
            auth.session_id,
            format!(
                "{REUSABLE_DEV_SESSION_PREFIX}{}",
                auth.cookie_name.trim_start_matches("t3_dev_session_")
            )
        );
        assert!(auth.matches("token"));
        assert!(!auth.matches("other"));
    }

    #[test]
    fn the_session_expiry_is_the_schema_maximum() {
        assert_eq!(REUSABLE_DEV_SESSION_EXPIRES_AT, "9999-12-31T23:59:59.999Z");
    }
}
