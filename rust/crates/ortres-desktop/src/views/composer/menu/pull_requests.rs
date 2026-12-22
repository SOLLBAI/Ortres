//! The pull requests after a `#`.

use std::collections::HashSet;

use ortres_client::composer_pull_requests::{
    PullRequest, hosts_that_searched, is_number_query, match_pull_requests,
    pull_request_context_record,
};
use ortres_shared::composer_context_legacy::upgrade_legacy_context_message::format_composer_context_reference;
use serde_json::Value;

use super::{Choice, Item, Lookup, Place};
use crate::i18n::I18n;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListTarget {
    pub project_id: String,
    /// Words to search for; the most recent pull requests without them.
    pub query: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberTarget {
    pub project_id: String,
    pub repository: String,
    pub number: u64,
}

pub struct Listed {
    entries: Vec<PullRequest>,
    searched_hosts: HashSet<String>,
    failed: bool,
}

impl Listed {
    pub fn read(result: &Value, project_id: &str) -> Self {
        let rows = |key| {
            result
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        let of_project = |row: &&Value| row.get("projectId").is_some_and(|id| id == project_id);
        Self {
            entries: rows("entries")
                .filter(of_project)
                .filter_map(PullRequest::read)
                .collect(),
            searched_hosts: hosts_that_searched(result),
            failed: rows("errors").any(|error| of_project(&error)),
        }
    }
}

#[derive(Default)]
pub struct PullRequests {
    /// Kept while the user types a number: the same list answers each.
    pub recent: Lookup<ListTarget, Listed>,
    pub searched: Lookup<ListTarget, Listed>,
    /// A pull request too old for the list, by its number.
    pub exact: Lookup<NumberTarget, Option<PullRequest>>,
}

impl PullRequests {
    pub fn look_up(&mut self, place: &Place<'_>, query: &str, now: f64) {
        let (Some(repository), project_id) = (place.repository, &place.info.project_id) else {
            return;
        };
        let target = |query: Option<&str>| ListTarget {
            project_id: project_id.clone(),
            query: query.map(str::to_owned),
        };
        if !is_number_query(query) {
            self.exact.aim(None, None);
            self.searched.aim(Some(target(Some(query))), Some(now));
            return;
        }
        self.searched.aim(None, None);
        self.recent.aim(Some(target(None)), None);
        let number = query.parse().ok().filter(|number| *number > 0);
        self.exact.aim(
            number.map(|number| NumberTarget {
                project_id: project_id.clone(),
                repository: repository.to_owned(),
                number,
            }),
            Some(now),
        );
    }

    pub fn leave(&mut self) {
        self.recent.aim(None, None);
        self.searched.aim(None, None);
        self.exact.aim(None, None);
    }

    /// Whether the list has to be asked for this number.
    pub fn is_listed(&self, target: &NumberTarget) -> bool {
        let entries = self.recent.current().map(|listed| &listed.entries);
        entries
            .into_iter()
            .flatten()
            .any(|entry| entry.number == target.number && entry.repository == target.repository)
    }

    fn list(&self, query: &str) -> &Lookup<ListTarget, Listed> {
        if is_number_query(query) {
            &self.recent
        } else {
            &self.searched
        }
    }

    pub fn is_searching(&self, query: &str) -> bool {
        self.list(query).is_waiting() || self.exact.is_waiting()
    }

    pub fn empty_text(&self, place: &Place<'_>, query: &str, i18n: &I18n) -> String {
        let list = self.list(query);
        if place.repository.is_none() {
            i18n.t("Pull requests are not available for this project.")
        } else if self.is_searching(query) {
            i18n.t("Finding pull request...")
        } else if list.failure().is_some() || list.current().is_some_and(|listed| listed.failed) {
            i18n.t("Pull requests could not be read for this project.")
        } else if query.is_empty() {
            i18n.t("No pull requests found in this repository.")
        } else {
            i18n.with("No pull request matches {query}.", &[("query", query)])
        }
    }

    pub fn items(&self, place: &Place<'_>, query: &str, i18n: &I18n) -> Vec<Item> {
        let Some(repository) = place.repository else {
            return Vec::new();
        };
        let nothing = HashSet::new();
        let listed = self.list(query).current();
        let exact = self.exact.current().and_then(Option::as_ref);
        let entries: Vec<PullRequest> = exact
            .into_iter()
            .chain(listed.into_iter().flat_map(|listed| &listed.entries))
            .cloned()
            .collect();
        let hosts = listed.map_or(&nothing, |listed| &listed.searched_hosts);
        match_pull_requests(
            &entries,
            &place.info.pull_requests,
            repository,
            query,
            hosts,
        )
        .iter()
        .map(|found| item(found, repository, i18n))
        .collect()
    }
}

fn item(found: &PullRequest, repository: &str, i18n: &I18n) -> Item {
    let record = pull_request_context_record(found);
    let state = match &*found.state {
        "merged" => i18n.in_context("pull request state", "Merged"),
        "closed" => i18n.in_context("pull request state", "Closed"),
        _ if found.is_draft => i18n.in_context("pull request state", "Draft"),
        _ => i18n.in_context("pull request state", "Open"),
    };
    let elsewhere = !found.repository.eq_ignore_ascii_case(repository.trim());
    Item {
        label: format!("#{}", found.number),
        description: if elsewhere {
            format!("{} · {}", found.repository, found.title)
        } else {
            found.title.clone()
        },
        badge: Some(state),
        choice: Choice::Refer {
            text: format_composer_context_reference(&record),
            record,
        },
        is_path: false,
    }
}
