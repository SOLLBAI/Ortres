//! Links that open a new thread with a prompt, from `packages/shared/src/promptLinks.ts`.

use url::Url;

use crate::composer_context_references::is_attachment_only_bootstrap_prompt;
use crate::connect_auth::DEFAULT_HOSTED_APP_URL;

const MAX_PROMPT_LENGTH: usize = 8_000;

/// `promptLinkFor`: a link on the hosted app, or `None` when the prompt cannot fit in one.
pub fn prompt_link(prompt: &str) -> Option<String> {
    prompt_link_with(prompt, &[])
}

/// The same with the GitHub `repository` (`owner/name`), and the `provider` and its `model`.
pub fn prompt_link_with_context(
    prompt: &str,
    repository: &str,
    provider: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    let mut context = vec![("repo", repository)];
    if let Some(provider) = provider {
        context.push(("provider", provider));
        context.extend(model.map(|model| ("model", model)));
    }
    prompt_link_with(prompt, &context)
}

/// `promptLinkRepositoryOf`: the GitHub repository of a project, as `owner/name`.
pub fn prompt_link_repository(identity: &serde_json::Value) -> Option<String> {
    let key = identity["origin"]["canonicalKey"]
        .as_str()
        .or_else(|| identity["canonicalKey"].as_str())?;
    let (owner, name) = key.strip_prefix("github.com/")?.split_once('/')?;
    let is_plain = |part: &str, others: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|it| it.is_ascii_alphanumeric() || others.contains(it))
    };
    let fits = is_plain(owner, "-")
        && !owner.starts_with('-')
        && is_plain(name, "._-")
        && !name.chars().all(|it| it == '.');
    fits.then(|| format!("{owner}/{name}"))
}

fn prompt_link_with(prompt: &str, context: &[(&str, &str)]) -> Option<String> {
    let trimmed = prompt.trim();
    if is_attachment_only_bootstrap_prompt(prompt)
        || trimmed.is_empty()
        || trimmed.encode_utf16().count() > MAX_PROMPT_LENGTH
    {
        return None;
    }
    let mut url = Url::parse(DEFAULT_HOSTED_APP_URL).ok()?.join("/new").ok()?;
    url.query_pairs_mut()
        .append_pair("prompt", trimmed)
        .extend_pairs(context);
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_repository_and_the_model() {
        let identity = serde_json::json!({
            "canonicalKey": "github.com/me/fork",
            "origin": { "canonicalKey": "github.com/team/app.js" },
        });
        let repository = prompt_link_repository(&identity).unwrap_or_default();
        assert_eq!(repository, "team/app.js");
        assert_eq!(
            prompt_link_with_context("go", &repository, Some("codex"), Some("m-1")).as_deref(),
            Some("https://app.t3.codes/new?prompt=go&repo=team%2Fapp.js&provider=codex&model=m-1")
        );
        let elsewhere = serde_json::json!({ "canonicalKey": "gitlab.com/team/app" });
        assert_eq!(prompt_link_repository(&elsewhere), None);
    }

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
