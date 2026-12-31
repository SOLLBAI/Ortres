//! What the box of the chat offers while a name or a command is typed.

use std::ops::Range;

use ortres_client::provider_skills::{
    find_provider, search_provider_skills, skill_label, slash_commands, user_invocable_skills,
    workspace_snapshot,
};
use ortres_shared::composer_trigger::{ComposerTriggerKind, detect_composer_trigger};
use serde_json::Value;

use super::super::workspace::Workspace;
use super::super::workspace::document::{flag, some_text, text, texts};
use super::strings::{BUILT_IN, RUN_COMMAND};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub label: String,
    pub detail: String,
    /// What takes the place of the typed text.
    pub insert: String,
    /// The member that is mentioned.
    pub member: Option<String>,
}

impl Suggestion {
    pub fn member(member: &Value) -> Self {
        let name = text(member, "name").to_owned();
        Self {
            insert: format!("@{name}"),
            label: name,
            detail: String::new(),
            member: some_text(member, "id").map(str::to_owned),
        }
    }

    fn command(name: &str, detail: &str) -> Self {
        Self {
            label: format!("/{name}"),
            detail: detail.to_owned(),
            insert: format!("/{name}"),
            member: None,
        }
    }
}

/// The command being typed right before the caret.
pub fn typed(draft: &str, caret: usize) -> Option<Range<usize>> {
    let trigger = detect_composer_trigger(draft, caret)?;
    (trigger.kind == ComposerTriggerKind::SlashCommand)
        .then_some(trigger.range_start..trigger.range_end)
}

/// The commands and skills of an agent; `None` when its provider cannot run now.
pub fn of(
    workspace: &Workspace,
    agent: &Value,
    query: &str,
    shows_skills: bool,
) -> Option<Vec<Suggestion>> {
    let provider = find_provider(workspace.config()?, text(agent, "providerInstanceId"))?;
    let is_ready = flag(provider, "enabled")
        && flag(provider, "installed")
        && !matches!(text(provider, "status"), "disabled" | "error");
    if !is_ready {
        return None;
    }
    let catalog = workspace
        .project()
        .and_then(|project| workspace_snapshot(provider, &project.root))
        .unwrap_or(provider);
    let own = texts(agent, "skills");
    let mut skills = user_invocable_skills(catalog);
    if !own.is_empty() {
        skills.retain(|skill| {
            own.iter()
                .any(|name| name == text(skill, "name") || name == text(skill, "displayName"))
        });
    }
    let commands = slash_commands(catalog, &skills)
        .into_iter()
        .filter(|command| {
            !BUILT_IN
                .iter()
                .any(|(name, _)| *name == text(command, "name"))
        })
        .map(|command| {
            let detail = some_text(command, "description").unwrap_or(RUN_COMMAND);
            Suggestion::command(text(command, "name"), detail)
        });
    let query = query.to_lowercase();
    let mut found: Vec<Suggestion> = BUILT_IN
        .iter()
        .map(|(name, detail)| Suggestion::command(name, detail))
        .chain(commands)
        .filter(|command| command.label.to_lowercase().contains(&query))
        .collect();
    found.sort_by_key(|command| !command.label[1..].to_lowercase().starts_with(&query));
    if !shows_skills {
        return Some(found);
    }
    let skills = search_provider_skills(skills, &query).into_iter();
    found.extend(skills.map(|skill| Suggestion {
        label: skill_label(skill),
        detail: text(skill, "description").to_owned(),
        insert: format!("${}", text(skill, "name")),
        member: None,
    }));
    Some(found)
}
