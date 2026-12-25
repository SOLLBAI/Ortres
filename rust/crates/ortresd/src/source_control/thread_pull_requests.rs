#![allow(dead_code)]

//! Port of `apps/server/src/sourceControl/threadPullRequests.ts`, with the functions it takes from
//! `makeThreadPullRequests` (`packages/source-control-core/src/shared/threadPullRequests.ts`).
//!
//! `ThreadPullRequestLink` and thread payloads are JSON values.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use ortres_shared::git_remote::canonical_repository_path;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_pull_requests::{
    ChangeRequestHosts, ChangeRequestLink,
    thread_pull_requests_of as stored_thread_pull_requests_of, updated_thread_pull_requests,
};
use serde_json::Value;

use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::source_control::source_control_definitions::source_control_definitions;

#[cfg(test)]
#[path = "thread_pull_requests_tests.rs"]
mod thread_pull_requests_tests;

/// `ThreadPullRequestKey`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThreadPullRequestKey {
    pub host: String,
    pub repository: String,
    pub number: u64,
}

/// `ThreadPullRequestKeySource`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadPullRequestKeySource {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub authority: Option<String>,
    pub url: Option<String>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn number_of(value: &Value) -> u64 {
    value["number"].as_u64().unwrap_or_default()
}

impl From<&Value> for ThreadPullRequestKeySource {
    fn from(link: &Value) -> Self {
        Self {
            host: text(link, "host").unwrap_or_default(),
            repository: text(link, "repository").unwrap_or_default(),
            number: number_of(link),
            authority: text(link, "authority"),
            url: text(link, "url"),
        }
    }
}

/// `ThreadPullRequestChain.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainKind {
    Native,
    Derived,
}

/// `ThreadPullRequestChain`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadPullRequestChain {
    pub kind: ChainKind,
    pub layers: Vec<Value>,
    /// One per layer: 0 for the base, parent's depth + 1 above it. Siblings share a depth.
    pub depths: Vec<usize>,
}

/// `visibleThreadPullRequests` (`packages/shared/src/threadPullRequests.ts`). Tombstones prevent
/// sync from re-adding hidden members.
pub fn visible_thread_pull_requests(links: &[Value]) -> Vec<Value> {
    links
        .iter()
        .filter(|link| link["source"] != "stack-dismissed")
        .cloned()
        .collect()
}

fn lower(text: &str) -> String {
    js_trim(text).to_lowercase()
}

struct Hosts(SourceControlDefinitionRegistry);

impl ChangeRequestHosts for Hosts {
    fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let link = self.0.parse_change_request_url(url)?.link;
        Some(ChangeRequestLink {
            host: link.host,
            repository: link.repository,
            number: link.number,
            authority: link.authority,
        })
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        self.0.canonical_repository_key(key)
    }

    fn has_repository_key(&self, key: &str) -> bool {
        self.0.find_by_repository_key(key).is_some()
    }
}

/// What `makeThreadPullRequests` returns. Thread pull request identity reads a link's URL through
/// the hosts in the registry.
pub struct ThreadPullRequests(Hosts);

/// `makeThreadPullRequests`.
pub fn make_thread_pull_requests(registry: SourceControlDefinitionRegistry) -> ThreadPullRequests {
    ThreadPullRequests(Hosts(registry))
}

/// `makeThreadPullRequests(sourceControlDefinitions)`.
pub fn thread_pull_requests() -> Result<ThreadPullRequests, String> {
    source_control_definitions().map(make_thread_pull_requests)
}

/// The stack snapshot that covers most of `members`; the longer one on a tie, then the first.
/// Saved snapshots can lag behind newer members of the same stack.
fn stack_layers(links: &[Value], members: &[usize]) -> Vec<u64> {
    let member_numbers: HashSet<u64> = members.iter().map(|&at| number_of(&links[at])).collect();
    let mut best: (usize, Vec<u64>) = (0, Vec::new());
    for (position, &at) in members.iter().enumerate() {
        let layers: Vec<u64> = links[at]["stack"]["layers"]
            .as_array()
            .map(|layers| layers.iter().map(number_of).collect())
            .unwrap_or_default();
        let coverage = layers
            .iter()
            .filter(|number| member_numbers.contains(number))
            .count();
        if position == 0 || coverage > best.0 || (coverage == best.0 && layers.len() > best.1.len())
        {
            best = (coverage, layers);
        }
    }
    best.1
}

impl ThreadPullRequests {
    /// `normalizeThreadPullRequestKey`.
    pub fn normalize_thread_pull_request_key(
        &self,
        key: &ThreadPullRequestKeySource,
    ) -> ThreadPullRequestKey {
        let repository = js_trim(&key.repository);
        let authority = key.authority.clone().or_else(|| {
            let parsed = self.0.parse_change_request_url(key.url.as_deref()?)?;
            (parsed.repository == canonical_repository_path(repository)
                && parsed.number == key.number)
                .then_some(parsed.authority)?
        });
        let host = authority.as_deref().unwrap_or(&key.host);
        let canonical =
            self.0
                .canonical_repository_key(&format!("{}/{}", lower(host), lower(repository)));
        let (host, repository) = canonical.split_once('/').unwrap_or((&canonical, ""));
        ThreadPullRequestKey {
            host: host.to_owned(),
            repository: repository.to_owned(),
            number: key.number,
        }
    }

    /// `legacyThreadPullRequestKey` for a `ThreadLinkedPullRequest`.
    pub fn legacy_thread_pull_request_key(
        &self,
        linked: &Value,
        fallback_host: Option<&str>,
    ) -> ThreadPullRequestKey {
        let number = number_of(linked);
        let url = linked["url"].as_str().unwrap_or_default();
        if let Some(parsed) = self
            .0
            .parse_change_request_url(url)
            .filter(|parsed| parsed.number == number)
            && (parsed.authority.is_some()
                || self
                    .0
                    .has_repository_key(&format!("{}/{}", parsed.host, parsed.repository)))
        {
            return self.normalize_thread_pull_request_key(&ThreadPullRequestKeySource {
                host: parsed.host,
                repository: parsed.repository,
                number: parsed.number,
                authority: parsed.authority,
                url: None,
            });
        }
        let host = match fallback_host {
            Some(host) => lower(host),
            None => reqwest::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(lower))
                .unwrap_or_default(),
        };
        ThreadPullRequestKey {
            host: if host.is_empty() {
                "unknown".to_owned()
            } else {
                host
            },
            repository: lower(linked["repository"].as_str().unwrap_or_default()),
            number,
        }
    }

    /// `threadPullRequestKeyOf`.
    pub fn thread_pull_request_key_of(&self, key: &ThreadPullRequestKeySource) -> String {
        let normalized = self.normalize_thread_pull_request_key(key);
        format!(
            "{}/{}#{}",
            normalized.host, normalized.repository, normalized.number
        )
    }

    /// `threadPullRequestKeysEqual`.
    pub fn thread_pull_request_keys_equal(
        &self,
        left: &ThreadPullRequestKeySource,
        right: &ThreadPullRequestKeySource,
    ) -> bool {
        self.thread_pull_request_key_of(left) == self.thread_pull_request_key_of(right)
    }

    /// `resolveThreadPullRequestChains`.
    pub fn resolve_thread_pull_request_chains(
        &self,
        links: &[Value],
    ) -> Vec<ThreadPullRequestChain> {
        let visible = visible_thread_pull_requests(links);
        let keys: Vec<ThreadPullRequestKey> = visible
            .iter()
            .map(|link| self.normalize_thread_pull_request_key(&link.into()))
            .collect();
        let mut chains = Vec::new();
        let mut placed: HashSet<&ThreadPullRequestKey> = HashSet::new();

        let mut native_stacks: IndexMap<(&str, &str, String), Vec<usize>> = IndexMap::new();
        for (at, link) in visible.iter().enumerate() {
            let Some(stack) = link.get("stack").filter(|stack| !stack.is_null()) else {
                continue;
            };
            let (key, id) = (&keys[at], text(stack, "id").unwrap_or_default());
            native_stacks
                .entry((&key.host, &key.repository, id))
                .or_default()
                .push(at);
        }
        for mut members in native_stacks.into_values() {
            let layers = stack_layers(&visible, &members);
            let order: HashMap<u64, usize> = layers.iter().copied().zip(0..).collect();
            members.sort_by_key(|&at| {
                let position = order.get(&number_of(&visible[at]));
                position.copied().unwrap_or(layers.len())
            });
            placed.extend(members.iter().map(|&at| &keys[at]));
            chains.push(ThreadPullRequestChain {
                kind: ChainKind::Native,
                depths: (0..members.len()).collect(),
                layers: members.iter().map(|&at| visible[at].clone()).collect(),
            });
        }

        let remaining: Vec<usize> = (0..visible.len())
            .filter(|&at| !placed.contains(&keys[at]))
            .collect();
        let branch_key = |at: usize, branch: &str| {
            let snapshot = visible[at].get("snapshot").filter(|it| !it.is_null())?;
            let key = &keys[at];
            Some((
                key.host.as_str(),
                key.repository.as_str(),
                text(snapshot, branch).unwrap_or_default(),
            ))
        };
        // `None` marks a head branch that two links share.
        let mut by_head = HashMap::new();
        for &at in &remaining {
            if let Some(key) = branch_key(at, "headBranch") {
                by_head
                    .entry(key)
                    .and_modify(|link| *link = None)
                    .or_insert(Some(at));
            }
        }
        let parent_of = |at: usize| -> Option<usize> {
            let parent = by_head.get(&branch_key(at, "baseBranch")?).copied()??;
            (parent != at).then_some(parent)
        };
        let mut children: HashMap<&ThreadPullRequestKey, Vec<usize>> = HashMap::new();
        for &at in &remaining {
            if let Some(parent) = parent_of(at) {
                children.entry(&keys[parent]).or_default().push(at);
            }
        }
        for &base in &remaining {
            if parent_of(base).is_some() {
                continue;
            }
            let (mut layers, mut depths) = (Vec::new(), Vec::new());
            let mut pending = vec![(base, 0)];
            while let Some((at, depth)) = pending.pop() {
                // Two links with one identity would otherwise share a child list and expand
                // forever.
                if !placed.insert(&keys[at]) {
                    continue;
                }
                layers.push(visible[at].clone());
                depths.push(depth);
                let below = children.get(&keys[at]).into_iter().flatten().rev();
                pending.extend(below.map(|&child| (child, depth + 1)));
            }
            if !layers.is_empty() {
                chains.push(ThreadPullRequestChain {
                    kind: ChainKind::Derived,
                    layers,
                    depths,
                });
            }
        }
        for &at in &remaining {
            if !placed.contains(&keys[at]) {
                chains.push(ThreadPullRequestChain {
                    kind: ChainKind::Derived,
                    layers: vec![visible[at].clone()],
                    depths: vec![0],
                });
            }
        }
        chains
    }

    /// `threadPullRequestsOf`. Older V2 event payloads stored one link; an explicit empty array
    /// means it was unlinked.
    pub fn thread_pull_requests_of(&self, thread: &Value) -> Vec<Value> {
        stored_thread_pull_requests_of(&self.0, thread)
    }

    /// `applyThreadPullRequestLinkUpdate`.
    pub fn apply_thread_pull_request_link_update(&self, thread: &Value, updated: &Value) -> Value {
        let mut next = thread.clone();
        next["pullRequests"] = updated_thread_pull_requests(&self.0, thread, updated).into();
        next
    }
}
