//! The commands after a `/` and the skills after a `$`, from `useComposerMenuItems.ts` and
//! `composerSlashCommandSearch.ts` in the web app. `/model`, `/side` and `/btw` open parts of
//! the web app this one does not have, so they are not offered.

use std::collections::HashMap;

use ortres_client::provider_skills::{
    Plan, SkillSource, SnapshotRefresh, find_provider, score_provider_skill,
    search_provider_skills, skill_label, skill_source, slash_commands, text, user_invocable_skills,
    workspace_snapshot,
};
use ortres_shared::composer_trigger::ComposerTrigger;
use ortres_shared::search_ranking::{
    QueryMatchInput, RankedSearchResult, insert_ranked_search_result, normalize_search_query,
    score_query_match,
};
use serde_json::Value;

use super::{Choice, Item, Place};
use crate::i18n::I18n;

/// A provider's skills and commands in one folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Catalog {
    pub instance_id: String,
    pub cwd: String,
}

/// What the server found in the folders looked at so far.
#[derive(Default)]
pub struct Catalogs {
    refreshes: HashMap<Catalog, SnapshotRefresh>,
    scanned: HashMap<Catalog, Value>,
}

impl Catalogs {
    fn snapshot<'a>(&'a self, config: Option<&'a Value>, catalog: &Catalog) -> Option<&'a Value> {
        config
            .and_then(|config| find_provider(config, &catalog.instance_id))
            .and_then(|provider| workspace_snapshot(provider, &catalog.cwd))
            .or_else(|| self.scanned.get(catalog))
    }

    pub fn plan(&mut self, config: Option<&Value>, catalog: &Catalog, now: i64) -> Plan {
        let mut refresh = self.refreshes.remove(catalog).unwrap_or_default();
        let plan = refresh.plan(self.snapshot(config, catalog), now);
        self.refreshes.insert(catalog.clone(), refresh);
        plan
    }

    pub fn receive(
        &mut self,
        catalog: Catalog,
        requested_at: i64,
        result: Option<&Value>,
        now: i64,
    ) {
        let snapshot = result
            .and_then(|result| find_provider(result, &catalog.instance_id))
            .and_then(|provider| workspace_snapshot(provider, &catalog.cwd));
        let complete =
            snapshot.is_some_and(|snapshot| !ortres_client::provider_skills::is_pending(snapshot));
        if let Some(refresh) = self.refreshes.get_mut(&catalog) {
            refresh.finish(requested_at, complete, now);
        }
        if let Some(snapshot) = snapshot {
            self.scanned.insert(catalog, snapshot.clone());
        }
    }

    pub fn is_scanning(&self, catalog: Option<&Catalog>) -> bool {
        catalog
            .and_then(|catalog| self.refreshes.get(catalog))
            .is_some_and(SnapshotRefresh::is_scanning)
    }

    /// The folder's own skills and commands, or else the machine's.
    fn read<'a>(&'a self, place: &'a Place<'_>) -> Option<&'a Value> {
        let config = place.config.map(AsRef::as_ref);
        let scanned = place
            .catalog()
            .and_then(|catalog| self.snapshot(config, &catalog));
        scanned.or_else(|| find_provider(config?, place.info.instance_id()?))
    }
}

fn badge(skill: &Value, short: bool, i18n: &I18n) -> String {
    let source = skill_source(skill);
    if short {
        return match source {
            SkillSource::App => i18n.in_context("skill source badge", "App"),
            SkillSource::Repo => i18n.in_context("skill source badge", "Repo"),
            SkillSource::Project => i18n.in_context("skill source badge", "Project"),
            SkillSource::Personal => i18n.in_context("skill source badge", "Personal"),
            SkillSource::System => i18n.in_context("skill source badge", "System"),
            SkillSource::Other => i18n.in_context("skill source badge", "Provider"),
        };
    }
    match source {
        SkillSource::App => i18n.t("App Skill"),
        SkillSource::Repo => i18n.t("Repo Skill"),
        SkillSource::Project => i18n.t("Project Skill"),
        SkillSource::Personal => i18n.t("Personal Skill"),
        SkillSource::System => i18n.t("System Skill"),
        SkillSource::Other => i18n.t("Provider Skill"),
    }
}

fn skill_item(skill: &Value, in_slash_menu: bool, i18n: &I18n) -> Item {
    let name = text(skill, "name").unwrap_or_default();
    let description = text(skill, "shortDescription").or_else(|| text(skill, "description"));
    let scope = text(skill, "scope").filter(|scope| !scope.is_empty());
    let label = skill_label(skill);
    Item {
        label: if in_slash_menu {
            format!("/skill:{label}")
        } else {
            label
        },
        description: match (description, scope) {
            (Some(description), _) => description.to_owned(),
            (None, Some(scope)) => i18n.with("{scope} skill", &[("scope", scope)]),
            (None, None) if in_slash_menu => String::new(),
            (None, None) => i18n.t("Run provider skill"),
        },
        badge: Some(badge(skill, in_slash_menu, i18n)),
        choice: Choice::Insert(format!("${name}")),
        is_path: false,
    }
}

enum Command<'a> {
    BuiltIn(&'a str),
    Provider(&'a str),
    Skill(&'a Value),
}

impl Command<'_> {
    /// `scoreSlashCommandItem`; lower is better.
    fn score(&self, description: &str, query: &str) -> Option<i64> {
        let name = match self {
            Self::BuiltIn(name) | Self::Provider(name) => *name,
            Self::Skill(skill) => {
                if query == "skill" {
                    return Some(0);
                }
                let wanted = query.strip_prefix("skill:").unwrap_or(query);
                let score = if wanted.is_empty() {
                    Some(0)
                } else {
                    score_provider_skill(skill, wanted)
                };
                return score.or_else(|| "skill".starts_with(query).then_some(i64::MAX));
            }
        };
        let score = |value: &str, base: i64, fuzzy, markers| {
            score_query_match(&QueryMatchInput {
                value: &value.to_lowercase(),
                query,
                exact_base: base,
                prefix_base: Some(base + 2),
                boundary_base: Some(base + 4),
                includes_base: Some(base + 6),
                fuzzy_base: fuzzy,
                boundary_markers: markers,
                ignore_position: false,
            })
        };
        let by_name = score(name, 0, Some(100), Some(&["-", "_", "/"]));
        let by_description = score(description, 20, None, None);
        by_name.into_iter().chain(by_description).min()
    }

    fn tie_breaker(&self) -> String {
        match self {
            Self::BuiltIn(name) => format!("0\0{name}"),
            Self::Provider(name) => format!("1\0{name}"),
            Self::Skill(skill) => format!("2\0{}", text(skill, "name").unwrap_or_default()),
        }
    }
}

pub fn slash_items(
    catalogs: &Catalogs,
    place: &Place<'_>,
    trigger: &ComposerTrigger,
    i18n: &I18n,
) -> Vec<Item> {
    let catalog = catalogs.read(place);
    let skills = catalog
        .filter(|_| place.show_skills)
        .map(user_invocable_skills)
        .unwrap_or_default();
    let mut items: Vec<(Command<'_>, Item)> = Vec::new();
    let named = |name: &str, description: String, choice| {
        let mut item = Item::insert(&format!("/{name}"), String::new());
        item.description = description;
        item.choice = choice;
        item
    };
    // Commands work only as the start of the message.
    if trigger.range_start == 0 {
        if place.can_start_fresh {
            let description = i18n.t("Start a fresh session; earlier messages stay visible");
            let item = named("clear", description, Choice::FreshSession);
            items.push((Command::BuiltIn("clear"), item));
        }
        if place.can_compact {
            let description = i18n.t(place
                .compaction_blocked
                .unwrap_or("Summarize the conversation to reduce context usage"));
            let item = named("compact", description, Choice::Compact);
            items.push((Command::BuiltIn("compact"), item));
        }
        let commands = catalog.map(|catalog| slash_commands(catalog, &skills));
        for command in commands.into_iter().flatten() {
            let name = text(command, "name").unwrap_or_default();
            // The built-in ones replace the provider's.
            if name == "compact" || (name == "clear" && place.can_start_fresh) {
                continue;
            }
            let hint = command.get("input").and_then(|input| text(input, "hint"));
            let description = text(command, "description").or(hint);
            let description =
                description.map_or_else(|| i18n.t("Run provider command"), str::to_owned);
            let choice = Choice::Insert(format!("/{name}"));
            items.push((Command::Provider(name), named(name, description, choice)));
        }
    }
    for skill in skills {
        items.push((Command::Skill(skill), skill_item(skill, true, i18n)));
    }
    let query = normalize_search_query(&trigger.query, Some(&|ch| ch == '/'));
    if query.is_empty() {
        return items.into_iter().map(|(_, item)| item).collect();
    }
    let mut ranked = Vec::new();
    for (command, item) in items {
        if let Some(score) = command.score(&item.description, &query) {
            let tie_breaker = command.tie_breaker();
            let candidate = RankedSearchResult {
                item,
                score,
                tie_breaker,
            };
            insert_ranked_search_result(&mut ranked, candidate, usize::MAX);
        }
    }
    ranked.into_iter().map(|entry| entry.item).collect()
}

pub fn skill_items(catalogs: &Catalogs, place: &Place<'_>, query: &str, i18n: &I18n) -> Vec<Item> {
    let skills = catalogs
        .read(place)
        .map(user_invocable_skills)
        .unwrap_or_default();
    search_provider_skills(skills, query)
        .into_iter()
        .map(|skill| skill_item(skill, false, i18n))
        .collect()
}
