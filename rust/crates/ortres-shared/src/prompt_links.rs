//! Links that open a new thread with a prompt, from `packages/shared/src/promptLinks.ts`.

use url::Url;

use crate::composer_context_references::is_attachment_only_bootstrap_prompt;
use crate::connect_auth::DEFAULT_HOSTED_APP_URL;

const MAX_PROMPT_LENGTH: usize = 8_000;

/// `promptLinkFor`: a link on the hosted app, or `None` when the prompt cannot fit in one.
pub fn prompt_link(prompt: &str) -> Option<String> {
    let trimmed = prompt.trim();
    if is_attachment_only_bootstrap_prompt(prompt)
        || trimmed.is_empty()
        || trimmed.encode_utf16().count() > MAX_PROMPT_LENGTH
    {
        return None;
    }
    let mut url = Url::parse(DEFAULT_HOSTED_APP_URL).ok()?.join("/new").ok()?;
    url.query_pairs_mut().append_pair("prompt", trimmed);
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_a_prompt_that_fits() {
        assert_eq!(
            prompt_link(" fix a & b\n").as_deref(),
            Some("https://app.t3.codes/new?prompt=fix+a+%26+b")
        );
        assert_eq!(prompt_link("  "), None);
        assert_eq!(prompt_link(&"a".repeat(MAX_PROMPT_LENGTH + 1)), None);
    }
}
