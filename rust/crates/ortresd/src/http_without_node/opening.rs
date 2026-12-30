//! What a client asks before it signs in, from `apps/server/src/http.ts`.

use std::sync::OnceLock;

use hmac::{Hmac, Mac};
use reqwest::Url;
use sha2::Sha256;

use super::{Answer, answer_with, failed};
use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::server_get_config::parts;

/// `DESKTOP_READINESS_CHALLENGE_MAX_LENGTH`.
const CHALLENGE_MAX_LENGTH: usize = 128;

static READINESS: OnceLock<Redacted> = OnceLock::new();

/// Lets this launch prove itself to the desktop app that started it, with the secret it was given.
pub fn prove_launch_with(secret: String) {
    let _ = READINESS.set(Redacted::make(secret));
}

/// The first request of every client.
pub(super) async fn descriptor() -> Answer {
    let parts = parts().await.ok_or_else(failed)?;
    let descriptor = parts.environment().await.ok_or_else(failed)?;
    answer_with(move || descriptor).await
}

/// `desktopReadinessProof`.
fn proof(secret: &str, challenge: &str) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(format!("t3-desktop-readiness:{challenge}").as_bytes());
    Some(hex::encode(mac.finalize().into_bytes()))
}

fn proof_for(secret: Option<&Redacted>, url: &Url) -> Option<String> {
    let (_, challenge) = url.query_pairs().find(|(name, _)| name == "challenge")?;
    if challenge.is_empty() || challenge.encode_utf16().count() > CHALLENGE_MAX_LENGTH {
        return None;
    }
    proof(secret?.value(), &challenge)
}

/// Answers only for a launch that was given a secret, so that the app can tell its own server from
/// any other listener at the same address.
pub(super) fn readiness(url: &Url) -> AssetResponse {
    match proof_for(READINESS.get(), url) {
        Some(proof) => AssetResponse::text(200, &proof),
        None => AssetResponse {
            status: 404,
            headers: Vec::new(),
            body: AssetBody::Empty,
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn proves_only_a_launch_that_was_given_a_secret() {
        // By Node's `crypto`, for the secret "Jefe" and the challenge "a b".
        const PROOF: &str = "635ba5b7f5baef70130bc68f882ff595b853f5d4c5998766b074a8abe1100d3a";
        let secret = Redacted::make("Jefe".to_owned());
        let url = |query: &str| Url::parse(&format!("http://localhost/x{query}")).unwrap();
        let proved = proof_for(Some(&secret), &url("?challenge=a%20b"));
        assert_eq!(proved.as_deref(), Some(PROOF));
        assert_eq!(proof_for(None, &url("?challenge=a")), None);
        let longest = format!("?challenge={}", "c".repeat(CHALLENGE_MAX_LENGTH));
        assert!(proof_for(Some(&secret), &url(&longest)).is_some());
        for query in ["", "?challenge=", &format!("{longest}c")] {
            assert_eq!(proof_for(Some(&secret), &url(query)), None, "{query}");
        }
    }
}
