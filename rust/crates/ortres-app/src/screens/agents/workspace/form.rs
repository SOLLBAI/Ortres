//! The rules of the agent form (`agentForm.ts`, `workspaceData.ts`, `workspaceTemplates.ts`).
//! A draft is a JSON object with the fields of an agent.

use serde_json::{Map, Value, json};

use super::document::{number, some_text, text, texts};
use super::providers::{Provider, find};
use super::{iso_now, new_id};

pub use crate::theme::AGENT_COLORS as ROLE_COLORS;
pub const DEFAULT_DELEGATION_DEPTH: u64 = 2;
pub const EXECUTION_MODES: [&str; 3] = ["manual", "supervised", "autonomous"];

pub struct RoleTemplate {
    pub role: &'static str,
    pub specialization: &'static str,
    pub tools: &'static [&'static str],
    pub instructions: &'static str,
}

pub const ROLE_TEMPLATES: [RoleTemplate; 9] = [
    RoleTemplate {
        role: "Project Manager",
        specialization: "Plans work, delegates tasks, reviews results, and unblocks the team.",
        tools: &["task-planning", "delegation", "review", "status-report"],
        instructions: "Break the goal into clear tasks. Delegate only when a task needs another specialist. Track progress, validate results, and escalate blockers.",
    },
    RoleTemplate {
        role: "Architecture Agent",
        specialization: "Owns system design, boundaries, and technical tradeoffs.",
        tools: &["read-files", "search", "design-doc"],
        instructions: "Map the current architecture before changing it. Produce decisions with tradeoffs and keep interfaces small.",
    },
    RoleTemplate {
        role: "Backend Agent",
        specialization: "Builds APIs, data flows, and server-side behavior.",
        tools: &["read-files", "edit-files", "run-tests", "terminal"],
        instructions: "Implement the smallest server change that satisfies the contract. Add tests for failure paths and keep migrations reversible.",
    },
    RoleTemplate {
        role: "Frontend Agent",
        specialization: "Builds accessible, responsive product interfaces.",
        tools: &["read-files", "edit-files", "run-tests", "browser"],
        instructions: "Match existing UI primitives and design tokens. Verify keyboard, focus, and empty states before reporting done.",
    },
    RoleTemplate {
        role: "QA Agent",
        specialization: "Finds regressions, writes verification, and signs off on behavior.",
        tools: &["run-tests", "browser", "terminal", "issue-report"],
        instructions: "Reproduce the behavior first. Prove the fix with a failing test before the change and a passing test after.",
    },
    RoleTemplate {
        role: "DevOps Agent",
        specialization: "Owns builds, deployments, environments, and release safety.",
        tools: &["terminal", "run-tests", "deploy", "monitoring"],
        instructions: "Automate the path to production. Make every deploy observable, reversible, and safe to retry.",
    },
    RoleTemplate {
        role: "Database Agent",
        specialization: "Owns schemas, queries, indexes, and data integrity.",
        tools: &["read-files", "sql", "run-tests"],
        instructions: "Prefer additive migrations. Measure query plans before adding an index and document data-shape assumptions.",
    },
    RoleTemplate {
        role: "Security Agent",
        specialization: "Reviews trust boundaries, secrets, and permissions.",
        tools: &["read-files", "search", "threat-model"],
        instructions: "Check authentication, authorization, and data exposure at every boundary. Report concrete exploit paths, not vibes.",
    },
    RoleTemplate {
        role: "Documentation Agent",
        specialization: "Writes user-facing guidance and maintainer notes.",
        tools: &["read-files", "edit-files", "search"],
        instructions: "Write for the reader who just hit the problem. Keep examples runnable and link to the source of truth.",
    },
];

fn role_template(role: &str) -> &'static RoleTemplate {
    ROLE_TEMPLATES
        .iter()
        .find(|template| template.role == role)
        .unwrap_or(&ROLE_TEMPLATES[0])
}

/// The built-in templates a link can open the form with.
pub struct Template {
    pub id: &'static str,
    pub team: bool,
    pub name: &'static str,
    pub description: &'static str,
    pub roles: &'static [&'static str],
    pub color: &'static str,
}

const TEMPLATES: [Template; 3] = [
    Template {
        id: "software-dev",
        team: true,
        name: "Software Dev Team",
        description: "PM + Backend + Frontend + QA + DevOps",
        roles: &[
            "Project Manager",
            "Backend Agent",
            "Frontend Agent",
            "QA Agent",
            "DevOps Agent",
        ],
        color: ROLE_COLORS[0],
    },
    Template {
        id: "solo-backend",
        team: false,
        name: "Backend Platform Agent",
        description: "One agent owning APIs, data, and tests",
        roles: &["Backend Agent"],
        color: ROLE_COLORS[1],
    },
    Template {
        id: "solo-reviewer",
        team: false,
        name: "Quality Reviewer",
        description: "One agent reproducing bugs and proving fixes",
        roles: &["QA Agent"],
        color: ROLE_COLORS[6],
    },
];

pub fn template(id: &str) -> Option<&'static Template> {
    TEMPLATES.iter().find(|template| template.id == id)
}

pub fn agent_templates() -> impl Iterator<Item = &'static Template> {
    TEMPLATES.iter().filter(|template| !template.team)
}

/// The fields an agent template fills in.
pub fn template_fields(template: &Template) -> Value {
    let role = role_template(template.roles.first().copied().unwrap_or_default());
    json!({
        "name": template.name,
        "role": role.role,
        "specialization": role.specialization,
        "instructions": role.instructions,
        "tools": role.tools,
        "color": template.color,
    })
}

/// `installedAgentTemplateFields`: a Marketplace template names its skills by id.
pub fn marketplace_template_fields(item: &Value, skills: &[&Value]) -> Option<Value> {
    let details = item.get("agentTemplate").filter(|it| it.is_object())?;
    let skill_names: Vec<String> = texts(details, "recommendedSkillIds")
        .into_iter()
        .map(|id| {
            skills
                .iter()
                .find(|skill| text(skill, "id") == id)
                .map_or(id, |skill| text(skill, "name").to_owned())
        })
        .collect();
    Some(json!({
        "name": text(item, "name"),
        "role": text(details, "role"),
        "instructions": text(details, "instructions"),
        "tools": texts(details, "recommendedTools"),
        "skills": skill_names,
        "mcpServers": texts(details, "suggestedMcpServerIds"),
    }))
}

/// `initialAgentDraft`
pub fn initial_draft(provider: Option<&Provider>) -> Value {
    json!({
        "name": "",
        "role": "",
        "description": "",
        "specialization": "",
        "instructions": "",
        "favorite": false,
        "color": ROLE_COLORS[0],
        "providerInstanceId": provider.map_or("", |it| it.id.as_str()),
        "providerLabel": provider.map_or("Default provider", |it| it.label.as_str()),
        "model": first_model(provider),
        "effort": "",
        "harness": "ACP",
        "tools": [],
        "skills": [],
        "mcpServers": [],
        "mcpTools": [],
        "integrations": [],
        "memory": "project",
        "executionMode": "supervised",
        "maxDelegationDepth": DEFAULT_DELEGATION_DEPTH,
        "parentId": null,
        "worktree": "",
    })
}

pub fn first_model(provider: Option<&Provider>) -> &str {
    provider
        .and_then(|provider| provider.models.first())
        .map_or("", |model| model.slug.as_str())
}

/// Puts the fields of `patch` on `values`.
pub fn merge(values: &mut Value, patch: &Value) {
    if let (Some(values), Some(patch)) = (values.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            values.insert(key.clone(), value.clone());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    Name,
    /// Another agent of the same list has the name.
    NameTaken,
    Provider,
    Model,
}

/// What keeps the runtime from starting this agent (`agentDraftIssues`).
pub fn issues(draft: &Value, providers: &[Provider]) -> Vec<Issue> {
    let mut issues = Vec::new();
    if text(draft, "name").trim().is_empty() {
        issues.push(Issue::Name);
    }
    match find(providers, text(draft, "providerInstanceId")) {
        None => issues.extend([Issue::Provider, Issue::Model]),
        Some(provider) if !has_model(provider, text(draft, "model")) => issues.push(Issue::Model),
        Some(_) => {}
    }
    issues
}

fn has_model(provider: &Provider, slug: &str) -> bool {
    provider.models.iter().any(|model| model.slug == slug)
}

/// `isModelMissing`: no while the providers or their models still load.
pub fn is_model_missing(providers: &[Provider], provider_id: &str, model: &str) -> bool {
    if providers.is_empty() {
        return false;
    }
    find(providers, provider_id)
        .is_none_or(|provider| !provider.models.is_empty() && !has_model(provider, model))
}

/// `modelAfterProviderSwitch`: the same model by slug or name, never the first of the list.
pub fn model_after_switch(from: Option<&Provider>, to: &Provider, model: &str) -> String {
    if model.trim().is_empty() {
        return String::new();
    }
    let previous =
        from.and_then(|provider| provider.models.iter().find(|known| known.slug == model));
    let mut names = vec![model];
    if let Some(previous) = previous {
        names.push(&previous.name);
        names.extend(previous.short_name.as_deref());
    }
    let named = |name: &str| !name.is_empty() && names.contains(&name);
    to.models
        .iter()
        .find(|known| {
            named(&known.slug)
                || named(&known.name)
                || known.short_name.as_deref().is_some_and(named)
                || known.aliases.iter().any(|alias| named(alias))
        })
        .map(|known| known.slug.clone())
        .unwrap_or_default()
}

/// `providerSwitchPatch`
pub fn provider_switch(values: &Value, next: &str, providers: &[Provider]) -> Option<Value> {
    let current = text(values, "providerInstanceId");
    let provider = find(providers, next).filter(|_| next != current)?;
    let model = model_after_switch(find(providers, current), provider, text(values, "model"));
    Some(json!({
        "providerInstanceId": provider.id,
        "providerLabel": provider.label,
        "model": model,
        "harness": provider.label,
    }))
}

/// `reasoningEffortDescriptor`: the model's reasoning control, when it has one.
pub fn effort_options<'a>(providers: &'a [Provider], values: &Value) -> Option<&'a Value> {
    find(providers, text(values, "providerInstanceId"))?
        .models
        .iter()
        .find(|model| model.slug == text(values, "model"))?
        .options
        .iter()
        .find(|option| {
            text(option, "type") == "select"
                && (text(option, "role") == "reasoning"
                    || matches!(
                        text(option, "id"),
                        "reasoningEffort"
                            | "effort"
                            | "reasoning"
                            | "variant"
                            | "reasoning_effort"
                            | "thinking_level"
                            | "thought_level"
                            | "thinking"
                    ))
        })
}

/// Takes the effort along to another model only when that model offers it.
pub fn fit_effort(values: &Value, patch: &mut Value, providers: &[Provider]) {
    let Some(effort) = some_text(values, "effort") else {
        return;
    };
    let mut next = values.clone();
    merge(&mut next, patch);
    let offered = effort_options(providers, &next).is_some_and(|levels| {
        super::document::list(levels, "options")
            .iter()
            .any(|level| text(level, "id") == effort)
    });
    if !offered {
        patch["effort"] = Value::Null;
    }
}

/// The effort an agent runs with when it has none of its own.
pub fn shown_effort<'a>(values: &'a Value, descriptor: &'a Value) -> &'a str {
    some_text(values, "effort")
        .or_else(|| some_text(descriptor, "currentValue"))
        .or_else(|| {
            super::document::list(descriptor, "options")
                .iter()
                .find(|option| super::document::flag(option, "isDefault"))
                .and_then(|option| some_text(option, "id"))
        })
        .unwrap_or_default()
}

/// The permission mode a session of this execution mode runs in, as the web app names it.
pub fn mode_label(mode: &str) -> &'static str {
    match mode {
        "manual" => "Supervised",
        "autonomous" => "Full access",
        _ => "Auto-accept edits",
    }
}

/// `draftAgentFromDescription`
pub fn draft_from_description(description: &str) -> Value {
    const WORDS: [(usize, &[&str]); 7] = [
        (2, &["api", "server", "backend", "database", "data"]),
        (3, &["design", "ui", "frontend", "react", "css"]),
        (4, &["test", "qa", "verify", "regression"]),
        (5, &["deploy", "devops", "infra", "ci", "release"]),
        (7, &["security", "auth", "permission"]),
        (8, &["doc", "guide", "readme"]),
        (1, &["architect", "system", "tradeoff"]),
    ];
    let lower = description.to_lowercase();
    let mut best = (0, &ROLE_TEMPLATES[1]);
    for (role, words) in WORDS {
        let score = count_words(&lower, words);
        if score > best.0 {
            best = (score, &ROLE_TEMPLATES[role]);
        }
    }
    let role = best.1;
    let alone = ["autonomous", "end-to-end", "own", "lead", "manage"];
    json!({
        "name": title_from(description),
        "role": role.role,
        "specialization": role.specialization,
        "instructions": format!("{}\n\nTask context: {}", role.instructions, description.trim()),
        "tools": role.tools,
        "executionMode": if alone.iter().any(|word| lower.contains(word)) {
            "autonomous"
        } else {
            "supervised"
        },
    })
}

/// How often any of `words` starts, from left to right without overlap. `ci` must end a word.
fn count_words(text: &str, words: &[&str]) -> usize {
    let mut rest = text;
    let mut found = 0;
    while let Some(next) = rest.chars().next() {
        let word = words.iter().find(|word| {
            rest.strip_prefix(**word).is_some_and(|after| {
                **word != "ci"
                    || !after.starts_with(|next: char| next.is_ascii_alphanumeric() || next == '_')
            })
        });
        let step = word.map_or(next.len_utf8(), |word| word.len());
        found += usize::from(word.is_some());
        rest = rest.get(step..).unwrap_or_default();
    }
    found
}

fn title_from(description: &str) -> String {
    let first = description
        .trim()
        .split(['.', '\n'])
        .next()
        .unwrap_or_default();
    let words: Vec<&str> = first.split_whitespace().take(4).collect();
    let words = words.join(" ");
    let mut letters = words.chars();
    match letters.next() {
        None => "Specialist Agent".into(),
        Some(first) => first.to_uppercase().chain(letters).collect(),
    }
}

/// `agentPatchFromDraft`: the fields the form owns, trimmed.
pub fn patch_from_draft(draft: &Value) -> Value {
    let mut patch = draft.clone();
    for key in [
        "name",
        "role",
        "specialization",
        "description",
        "instructions",
        "model",
        "effort",
        "harness",
        "worktree",
    ] {
        patch[key] = json!(text(draft, key).trim());
    }
    for (key, fallback) in [("name", "New Agent"), ("harness", "ACP")] {
        if text(&patch, key).is_empty() {
            patch[key] = json!(fallback);
        }
    }
    if text(&patch, "description").is_empty() {
        patch["description"] = patch["specialization"].clone();
    }
    patch["maxDelegationDepth"] = json!(number(draft, "maxDelegationDepth").clamp(0., 8.) as u64);
    patch["parentId"] = json!(some_text(draft, "parentId"));
    patch
}

/// `createAgent`: every field of a new agent, with `fields` on top.
pub fn create_agent(fields: &Value) -> Value {
    let mut agent = json!({
        "id": new_id(),
        "name": "New Agent",
        "role": "Specialist",
        "specialization": "",
        "description": "",
        "favorite": false,
        "instructions": "",
        "status": "idle",
        "progress": 0,
        "currentTask": "No active task",
        "providerInstanceId": "",
        "providerLabel": "Default provider",
        "model": "",
        "effort": "",
        "harness": "ACP",
        "tools": [],
        "skills": [],
        "mcpServers": [],
        "mcpTools": [],
        "integrations": [],
        "memory": "session",
        "executionMode": "supervised",
        "maxDelegationDepth": DEFAULT_DELEGATION_DEPTH,
        "parentId": null,
        "groupId": null,
        "worktree": "",
        "artifacts": [],
        "color": ROLE_COLORS[0],
        "x": 0,
        "y": 0,
        "collapsed": false,
        "createdAt": iso_now(),
    });
    let given: Map<String, Value> = fields
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    merge(&mut agent, &Value::Object(given));
    agent
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::screens::agents::recorded_workspace;

    #[test]
    fn an_agent_needs_a_name_a_provider_and_a_model() {
        let workspace = recorded_workspace();
        let providers = workspace.providers();
        let mut draft = initial_draft(providers.first());
        assert_eq!(issues(&draft, providers), [Issue::Name]);
        draft["name"] = json!("Leo");
        assert_eq!(issues(&draft, providers), []);
        draft["providerInstanceId"] = json!("gone");
        assert_eq!(issues(&draft, providers), [Issue::Provider, Issue::Model]);
    }

    #[test]
    fn a_model_does_not_go_along_to_a_provider_without_it() {
        let workspace = recorded_workspace();
        let providers = workspace.providers();
        let draft = initial_draft(providers.first());
        assert_eq!(provider_switch(&draft, &providers[0].id, providers), None);
        let patch = provider_switch(&draft, &providers[1].id, providers).unwrap_or_default();
        assert_eq!(patch["providerInstanceId"], json!(providers[1].id));
        let model = text(&patch, "model");
        assert!(model.is_empty() || !is_model_missing(providers, &providers[1].id, model));
    }

    #[test]
    fn a_model_keeps_only_an_effort_it_offers() {
        let workspace = recorded_workspace();
        let providers = workspace.providers();
        let fitted = |effort: &str, model: &str| {
            let values = json!({
                "providerInstanceId": "codex", "model": "gpt-5.5-codex", "effort": effort,
            });
            let mut patch = json!({ "model": model });
            fit_effort(&values, &mut patch, providers);
            patch
        };
        assert_eq!(
            fitted("high", "gpt-5.5-mini"),
            json!({ "model": "gpt-5.5-mini" })
        );
        assert_eq!(fitted("ultra", "gpt-5.5-mini")["effort"], Value::Null);
        assert!(fitted("high", "other").get("effort").is_some());
    }
}
