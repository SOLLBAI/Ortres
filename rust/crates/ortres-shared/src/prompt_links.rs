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

/// `promptLinkRepositoryOf`: the repository of a project for the hosted new-thread link.
/// GitHub keeps the short `owner/name` form; other forges use their browser URL so the hosted
/// app can match the canonical key and its pull request path.
pub fn prompt_link_repository(identity: &serde_json::Value) -> Option<String> {
    let key = identity["origin"]["canonicalKey"]
        .as_str()
        .or_else(|| identity["canonicalKey"].as_str())?;
    let (host, path) = key.split_once('/')?;
    let host = host.trim().to_ascii_lowercase();
    let segments: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if host.is_empty() || segments.len() < 2 {
        return None;
    }
    let plain = |part: &str, extras: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|it| it.is_ascii_alphanumeric() || extras.contains(it))
    };
    let valid_path = segments
        .iter()
        .all(|segment| plain(segment, "._-") && !segment.chars().all(|it| it == '.'));
    if !valid_path || (!plain(segments[0], "-") && host == "github.com") {
        return None;
    }
    let path = segments.join("/");
    if host == "github.com" {
        if segments.len() != 2 {
            return None;
        }
        return Some(path);
    }
    if host == "dev.azure.com" && !(segments.len() >= 4 && segments[segments.len() - 2] == "_git") {
        return None;
    }
    Some(format!("https://{host}/{path}"))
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
        let bitbucket = serde_json::json!({ "canonicalKey": "bitbucket.org/team/app" });
        assert_eq!(
            prompt_link_repository(&bitbucket).as_deref(),
            Some("https://bitbucket.org/team/app")
        );
        let gitlab = serde_json::json!({ "canonicalKey": "gitlab.com/team/sub/app" });
        assert_eq!(
            prompt_link_repository(&gitlab).as_deref(),
            Some("https://gitlab.com/team/sub/app")
        );
        let azure = serde_json::json!({
            "canonicalKey": "dev.azure.com/org/project/_git/app"
        });
        assert_eq!(
            prompt_link_repository(&azure).as_deref(),
            Some("https://dev.azure.com/org/project/_git/app")
        );
        let azure_without_git = serde_json::json!({
            "canonicalKey": "dev.azure.com/org/project/app"
        });
        assert_eq!(prompt_link_repository(&azure_without_git), None);
        assert_eq!(
            prompt_link_with_context("go", "https://gitlab.com/team/sub/app", None, None)
                .as_deref(),
            Some(
                "https://app.t3.codes/new?prompt=go&repo=https%3A%2F%2Fgitlab.com%2Fteam%2Fsub%2Fapp"
            )
        );
        let elsewhere = serde_json::json!({ "canonicalKey": "not-a-repository" });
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
