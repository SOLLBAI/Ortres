#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/PullRequestProviderRegistry.ts`.
//!
//! The hosts' pull request APIs share no trait, so the registry is generic over what it holds; a
//! built registry holds each driver's `DriverPullRequests`.

use std::collections::HashMap;

use crate::forge::source_control_core::server_driver::DriverPullRequests;
use crate::source_control::built_in_drivers::SourceControlDriverEntry;

pub struct PullRequestProviderRegistry<P = DriverPullRequests> {
    by_kind: HashMap<String, P>,
    kinds: Vec<String>,
}

impl<P: Clone> PullRequestProviderRegistry<P> {
    /// `fromProviders`: each provider under its kind; a later one wins its kind.
    pub fn from_providers(providers: Vec<(String, P)>) -> Self {
        let kinds = providers.iter().map(|(kind, _)| kind.clone()).collect();
        Self {
            by_kind: providers.into_iter().collect(),
            kinds,
        }
    }

    pub fn get(&self, kind: &str) -> Option<P> {
        self.by_kind.get(kind).cloned()
    }

    pub fn kinds(&self) -> &[String] {
        &self.kinds
    }
}

/// `make`: the pull request API of every driver that reads pull requests, in registry order.
pub fn make(drivers: &[SourceControlDriverEntry]) -> PullRequestProviderRegistry {
    PullRequestProviderRegistry::from_providers(
        drivers
            .iter()
            .filter_map(|entry| {
                let pull_requests = entry.instance.pull_requests.clone()?;
                Some((entry.driver.kind.clone(), pull_requests))
            })
            .collect(),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::source_control::test_drivers;
    use std::sync::Arc;

    #[test]
    fn holds_only_the_drivers_that_read_pull_requests() {
        let mut github = test_drivers::entry("github");
        github.instance.pull_requests = Some(Arc::new("github api"));
        let registry = make(&[github, test_drivers::entry("gitlab")]);
        assert_eq!(registry.kinds(), ["github"]);
        let api = registry.get("github").expect("github");
        assert_eq!(api.downcast_ref::<&str>(), Some(&"github api"));
        assert!(registry.get("gitlab").is_none());
    }
}
