#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/textGeneration/ThreadTitleLinks.ts`.

use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{StreamExt as _, iter};
use ortres_shared::js_text::is_js_space;
use reqwest::Url;
use serde::Serialize;

use crate::server_source_control_provider::{SourceControlLinkSubject, SourceControlProviderError};
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;

/// `resolveThreadTitleLinks` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveThreadTitleLinksInput {
    pub message: String,
    pub cwd: String,
}

#[derive(Serialize)]
struct EncodedSubject<'a> {
    title: &'a str,
    body: &'a str,
}

/// `encodeSubject`.
pub fn encode_subject(title: &str, body: &str) -> Result<String, serde_json::Error> {
    serde_json::to_string(&EncodedSubject { title, body })
}

fn slice_utf16(value: &str, limit: usize) -> String {
    let units: Vec<u16> = value.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

fn ends_the_match(character: char) -> bool {
    is_js_space(character) || matches!(character, '<' | '>' | '"' | '\'' | ')' | ']' | '`')
}

fn summarize(
    url: String,
    lookup: BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>,
) -> impl std::future::Future<Output = String> {
    async move {
        match tokio::time::timeout(Duration::from_secs(3), lookup).await {
            Ok(Ok(subject)) => {
                let title = slice_utf16(&subject.title, 300);
                let body = subject
                    .body
                    .as_deref()
                    .map(|body| slice_utf16(body, 1_200))
                    .unwrap_or_default();
                match encode_subject(&title, &body) {
                    Ok(summary) => format!("{url}\n{summary}"),
                    Err(_) => format!("{url}: unavailable"),
                }
            }
            _ => format!("{url}: unavailable"),
        }
    }
}

/// `resolveThreadTitleLinks`.
pub async fn resolve_thread_title_links(
    providers: &SourceControlProviderRegistry,
    input: ResolveThreadTitleLinksInput,
) -> Option<String> {
    let mut links: Vec<(
        String,
        BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>,
    )> = Vec::new();
    let message = input.message.as_str();
    let mut cursor = 0usize;
    while let Some(offset) = message[cursor..].find("https://") {
        let start = cursor + offset;
        let body_start = start + "https://".len();
        let mut end = body_start;
        for character in message[body_start..].chars() {
            if ends_the_match(character) {
                break;
            }
            end += character.len_utf8();
        }
        if end == body_start {
            cursor = body_start;
            continue;
        }
        let candidate = message[start..end].trim_end_matches(['.', ',', ':', ';', '!', '?', '*']);
        cursor = end;
        let Ok(mut url) = Url::parse(candidate) else {
            continue;
        };
        url.set_fragment(None);
        url.set_query(None);
        let href = url.to_string();
        if links.iter().any(|(seen, _)| seen == &href) {
            continue;
        }
        let Some(lookup) = providers.resolve_link(&input.cwd, &url) else {
            continue;
        };
        links.push((href, lookup));
        if links.len() == 2 {
            break;
        }
    }
    let summaries: Vec<String> = iter(
        links
            .into_iter()
            .map(|(url, lookup)| summarize(url, lookup)),
    )
    .buffered(2)
    .collect()
    .await;
    if summaries.is_empty() {
        None
    } else {
        Some(summaries.join("\n\n"))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
    use crate::forge::source_control_core::server_discovery::{
        SourceControlApiDiscoverySpec, SourceControlProviderDiscoverySpec,
    };
    use crate::forge::source_control_core::shared_definition::http_url::{
        SourceControlHost, make_source_control_definition_registry,
    };
    use crate::forge::source_control_core::shared_definition::{
        GitRemoteHost, ParsedChangeRequestUrl, SourceControlDefinition,
    };
    use crate::server_source_control_provider::{
        ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
        GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
        ListChangeRequestsInput, SourceControlProvider, SourceControlProviderInfo,
        SourceControlRepositoryCloneUrls,
    };
    use crate::source_control::source_control_provider_registry::{
        SourceControlProviderRegistration, SourceControlProviderRegistryServices,
    };
    use crate::source_control::test_host::ProbeHost;

    type Resolve = dyn Fn(
            &str,
            &Url,
        ) -> Option<
            BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>,
        > + Send
        + Sync;

    struct TestDefinition(SourceControlDefinition);

    impl SourceControlHost for TestDefinition {
        fn definition(&self) -> &SourceControlDefinition {
            &self.0
        }

        fn parse_change_request_url(&self, _url: &Url) -> Option<ParsedChangeRequestUrl> {
            None
        }

        fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
            (remote.hostname == "forge.test").then(|| SourceControlProviderInfo {
                kind: "test-forge".to_owned(),
                name: "Test Forge".to_owned(),
                base_url: format!("https://{}", remote.host),
            })
        }
    }

    struct TestLinkProvider {
        resolve: Box<Resolve>,
    }

    impl SourceControlProvider for TestLinkProvider {
        fn kind(&self) -> &str {
            "test-forge"
        }

        fn resolve_link(
            &self,
            cwd: &str,
            url: &Url,
        ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
        {
            (self.resolve)(cwd, url)
        }

        fn list_change_requests(
            &self,
            _input: ListChangeRequestsInput,
        ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>> {
            Box::pin(std::future::pending())
        }

        fn get_change_request(
            &self,
            _input: GetChangeRequestInput,
        ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>> {
            Box::pin(std::future::pending())
        }

        fn create_change_request(
            &self,
            _input: CreateChangeRequestInput,
        ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
            Box::pin(std::future::pending())
        }

        fn get_repository_clone_urls(
            &self,
            _input: GetRepositoryCloneUrlsInput,
        ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
        {
            Box::pin(std::future::pending())
        }

        fn create_repository(
            &self,
            _input: CreateRepositoryInput,
        ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
        {
            Box::pin(std::future::pending())
        }

        fn get_default_branch(
            &self,
            _input: GetDefaultBranchInput,
        ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
            Box::pin(std::future::pending())
        }

        fn checkout_change_request(
            &self,
            _input: CheckoutChangeRequestInput,
        ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
            Box::pin(std::future::pending())
        }
    }

    fn registry(
        resolve: impl Fn(
            &str,
            &Url,
        ) -> Option<
            BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>,
        > + Send
        + Sync
        + 'static,
    ) -> SourceControlProviderRegistry {
        let definition: SourceControlDefinition = serde_json::from_value(json!({
            "kind": "test-forge",
            "label": "Test Forge",
            "pickerLabel": "Test Forge",
            "icon": null,
            "changeRequest": {
                "shortLabel": "PR",
                "shortLabelWithArticle": "a PR",
                "singular": "pull request",
                "plural": "pull requests"
            },
            "repositoryPathHint": "owner/repo",
            "publicHost": "forge.test",
            "publishDescription": "Your account"
        }))
        .expect("definition");
        let definitions = make_source_control_definition_registry(
            vec![Arc::new(TestDefinition(definition))],
            &[],
            &[],
        )
        .expect("definitions");
        SourceControlProviderRegistry::with_providers(
            SourceControlProviderRegistryServices {
                cwd: "/server".to_owned(),
                host: Arc::new(ProbeHost {
                    run: Arc::new(|_| Box::pin(std::future::pending())),
                    remotes: json!({ "remotes": [] }),
                    settings: Arc::default(),
                }),
                definitions: Arc::new(definitions),
                host_services: Arc::new(HostServices::process),
                clock: Arc::new(std::time::Instant::now),
            },
            vec![SourceControlProviderRegistration {
                kind: "test-forge".to_owned(),
                provider: Arc::new(TestLinkProvider {
                    resolve: Box::new(resolve),
                }),
                discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
                    kind: "test-forge".to_owned(),
                    label: "test-forge".to_owned(),
                    install_hint: String::new(),
                    probe_auth: Arc::new(|| Box::pin(std::future::pending())),
                }),
            }],
        )
    }

    #[tokio::test]
    async fn uses_provider_selected_links_deduplicates_anchors_and_bounds_lookups_and_summaries() {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = Arc::clone(&calls);
        let registry = registry(move |cwd: &str, url: &Url| {
            if url.host_str() != Some("forge.test") {
                return None;
            }
            assert_eq!(cwd, "/tmp/project");
            recorded.lock().unwrap().push(url.to_string());
            Some(Box::pin(std::future::ready(Ok(SourceControlLinkSubject {
                title: "t".repeat(400),
                body: Some("b".repeat(2_000)),
            }))))
        });
        let result = resolve_thread_title_links(
            &registry,
            ResolveThreadTitleLinksInput {
                cwd: "/tmp/project".to_owned(),
                message: "https://docs.test/guide **https://forge.test/change/1**: [https://forge.test/change/1] https://forge.test/change/1#discussion https://forge.test/change/1?view=full `https://forge.test/change/2` https://forge.test/change/2. https://forge.test/change/3".to_owned(),
            },
        )
        .await;
        let calls = calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            ["https://forge.test/change/1", "https://forge.test/change/2"]
        );
        assert_eq!(
            result,
            Some(
                calls
                    .iter()
                    .map(|url| format!(
                        "{url}\n{}",
                        encode_subject(&"t".repeat(300), &"b".repeat(1_200)).unwrap()
                    ))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            )
        );
    }

    #[tokio::test]
    async fn keeps_lookup_failure_out_of_generation_and_skips_unlinked_messages() {
        let registry = registry(|_: &str, _: &Url| {
            Some(Box::pin(std::future::ready(Err(
                SourceControlProviderError {
                    provider: "unknown".to_owned(),
                    operation: "resolveLink".to_owned(),
                    cwd: "/tmp".to_owned(),
                    command: None,
                    repository: None,
                    reference: None,
                    detail: "Unavailable".to_owned(),
                    cause: None,
                },
            ))))
        });
        assert_eq!(
            resolve_thread_title_links(
                &registry,
                ResolveThreadTitleLinksInput {
                    cwd: "/tmp".to_owned(),
                    message: "Fix pairing".to_owned(),
                },
            )
            .await,
            None
        );
        let result = resolve_thread_title_links(
            &registry,
            ResolveThreadTitleLinksInput {
                cwd: "/tmp".to_owned(),
                message: "https://forge.test/change/1".to_owned(),
            },
        )
        .await;
        assert!(result.unwrap().contains("unavailable"));
    }
}
