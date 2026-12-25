#![allow(dead_code)]

//! Port of `apps/server/src/sourceControl/sourceControlDefinitions.ts`.

use std::sync::{Arc, LazyLock};

use indexmap::IndexSet;
use regex::Regex;

use crate::forge::source_control_azure_devops::server_driver as azure_devops;
use crate::forge::source_control_bitbucket::server_driver as bitbucket;
use crate::forge::source_control_core::server_driver::SourceControlDriver;
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_core::shared_definition::http_url::{
    SourceControlDefinitionRegistry, SourceControlHost,
};
use crate::forge::source_control_cursor_origin::server_driver as cursor_origin;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_forgejo::server_driver as forgejo;
use crate::forge::source_control_gitcafe::server_driver as gitcafe;
use crate::forge::source_control_github::server_driver as github;
use crate::forge::source_control_gitlab::server_driver as gitlab;
use crate::forge::source_control_tanstack_source::server_driver as tanstack_source;
use crate::node_calls::NodeCalls;

#[cfg(test)]
#[path = "source_control_definitions_tests.rs"]
mod source_control_definitions_tests;

/// `BUILT_IN_SOURCE_CONTROL_DRIVER_LIST`.
///
/// In the shared registry's order, which is the order hosts are listed and probed in. Feature
/// flags leave some out; see `built_in_drivers`. `node` is what GitHub's driver refreshes its app
/// sign-in with.
pub fn built_in_source_control_driver_list(
    definitions: &SourceControlDefinitionRegistry,
    node: Arc<NodeCalls>,
) -> Result<Vec<SourceControlDriver>, String> {
    let host = |kind: &str| -> Result<Arc<dyn SourceControlHost>, String> {
        let mut hosts = definitions.definitions().iter();
        hosts
            .find(|host| host.definition().kind == kind)
            .cloned()
            .ok_or_else(|| format!("No source control definition for {kind}."))
    };
    let definition = |kind: &str| -> Result<SourceControlDefinition, String> {
        Ok(host(kind)?.definition().clone())
    };
    Ok(vec![
        github::driver(definition("github")?, node),
        cursor_origin::driver(definition("cursor-origin")?),
        gitlab::driver(definition("gitlab")?),
        gitcafe::driver(definition("gitcafe")?),
        tanstack_source::driver(definition("tanstack-source")?),
        forgejo::driver(definition("forgejo")?),
        bitbucket::driver(host("bitbucket")?),
        azure_devops::driver(definition("azure-devops")?),
    ])
}

/// `sourceControlDefinitions`.
pub fn source_control_definitions() -> Result<SourceControlDefinitionRegistry, String> {
    built_in_source_control_definitions()
}

fn close_commands(
    definitions: &SourceControlDefinitionRegistry,
) -> impl Iterator<Item = &'static Regex> {
    definitions
        .definitions()
        .iter()
        .filter_map(|definition| definition.change_request_close_command())
}

/// `isChangeRequestCloseCommand`: a host CLI command that merges or closes a change request, such
/// as `gh pr merge`.
pub fn is_change_request_close_command(
    definitions: &SourceControlDefinitionRegistry,
    command: &str,
) -> bool {
    close_commands(definitions).any(|close| close.is_match(command))
}

// A quoted or bare shell word. An unclosed quote, as Codex's `/bin/zsh -lc "gh pr merge 19"`
// leaves after the match, runs to the end.
static SHELL_WORD: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#""((?:\\(?s:.)|[^"\\])*)"?|'([^']*)'?|((?:\\(?s:.)|[^[\s\u{FEFF}--\u{85}]"'\\])+)"#,
    )
    .ok()
});

// A whole word that names one, so a number inside `--subject "Release 20"` does not.
static NAMED_CHANGE_REQUEST: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^(?:--?[0-9A-Za-z_-]+=)?#?([0-9]+)$|^[^[\s\u{FEFF}--\u{85}]]*/(?:pulls?|merge_requests)/([0-9]+)/?$",
    )
    .ok()
});

/// What `changeRequestsClosedBy` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClosedChangeRequests {
    Any,
    Named(IndexSet<u64>),
}

/// The number the arguments of one merge or close command name.
fn target_of(arguments: &str) -> Option<u64> {
    let shell_word = SHELL_WORD.as_ref()?;
    let named = NAMED_CHANGE_REQUEST.as_ref()?;
    for word in shell_word.captures_iter(arguments) {
        // A comment ends the command.
        if let Some(rest) = word.get(3).and_then(|bare| bare.as_str().strip_prefix('#'))
            && (rest.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return None;
        }
        let text = (1..=3).find_map(|group| word.get(group));
        let target = text
            .and_then(|text| named.captures(text.as_str()))
            .and_then(|found| found.get(1).or_else(|| found.get(2)));
        // Every host's merge and close takes one change request, so any later one is option text.
        if let Some(target) = target {
            return Some(target.as_str().parse().unwrap_or(u64::MAX));
        }
    }
    None
}

/// `changeRequestsClosedBy`: the change request numbers a merge or close command names, or `Any`
/// when one names none, as a bare `gh pr merge` on the checked-out branch or `gh stack merge` does.
pub fn change_requests_closed_by(
    definitions: &SourceControlDefinitionRegistry,
    command: &str,
) -> ClosedChangeRequests {
    let mut named = IndexSet::new();
    for close in close_commands(definitions) {
        for found in close.find_iter(command) {
            // From the match's start, since Azure's match runs through `--id` to `--status`.
            let arguments = &command[found.start()..];
            let end = arguments
                .find([';', '&', '|', '\n'])
                .unwrap_or(arguments.len());
            let Some(target) = target_of(&arguments[..end]) else {
                return ClosedChangeRequests::Any;
            };
            named.insert(target);
        }
    }
    if named.is_empty() {
        ClosedChangeRequests::Any
    } else {
        ClosedChangeRequests::Named(named)
    }
}
