use core::prelude::v1::test;
use serde_json::json;

use super::catalog::{find_model, models, starting_selection};
use super::options::{Control, Level, controls, effort_bars, summary, with_option};
use super::view::{Line, lines};
use crate::screens::thread::composer::recorded::config;

fn slugs(lines: &[Line]) -> Vec<&str> {
    let slugs = lines.iter().filter_map(|line| match line {
        Line::Model { slug, .. } => Some(slug.as_str()),
        _ => None,
    });
    slugs.collect()
}

#[test]
fn a_new_thread_uses_the_configured_model_only_while_its_provider_works() {
    let config = config();
    let sonnet = json!({ "instanceId": "claudeAgent", "model": "sonnet" });
    assert_eq!(starting_selection(&config, Some(&sonnet)), Some(sonnet));
    let codex = json!({ "instanceId": "codex", "model": "gpt" });
    let fallback = json!({ "instanceId": "claudeAgent", "model": "opus" });
    assert_eq!(starting_selection(&config, Some(&codex)), Some(fallback));
    assert_eq!(starting_selection(&json!({ "providers": [] }), None), None);
}

#[test]
fn models_of_a_provider_that_does_not_work_stay_listed_but_off() {
    let models = models(&config());
    let off = models.iter().filter(|model| model.unavailable.is_some());
    assert_eq!(off.map(|model| &*model.slug).collect::<Vec<_>>(), ["gpt"]);
}

#[test]
fn the_list_follows_the_tab_and_the_search() {
    let config = config();
    assert_eq!(slugs(&lines(&config, None, "", false)), ["sonnet"]);
    let provider = Some("claudeAgent");
    assert_eq!(
        slugs(&lines(&config, provider, "", false)),
        ["opus", "sonnet"]
    );
    assert_eq!(slugs(&lines(&config, provider, "son", false)), ["sonnet"]);
    assert!(lines(&config, provider, "zzz", false).is_empty());
}

#[test]
fn legacy_models_wait_behind_a_line() {
    let mut config = config();
    config["providers"][0]["models"][1]["isLegacy"] = json!(true);
    let folded = lines(&config, Some("claudeAgent"), "", false);
    assert_eq!(slugs(&folded), ["opus"]);
    assert_eq!(folded.last(), Some(&Line::Legacy));
    let open = lines(&config, Some("claudeAgent"), "", true);
    assert_eq!(slugs(&open), ["opus", "sonnet"]);
}

#[test]
fn an_effort_shows_its_default_until_one_is_picked() {
    let config = config();
    let selection = json!({ "instanceId": "claudeAgent", "model": "opus" });
    let model = find_model(&config, "claudeAgent", "opus").unwrap();
    let held = controls(model, &selection);
    assert_eq!(summary(&held).as_deref(), Some("Medium"));
    let next = with_option(&selection, &held, "effort", json!("high"));
    assert_eq!(
        next["options"],
        json!([{ "id": "effort", "value": "high" }])
    );
    assert_eq!(summary(&controls(model, &next)).as_deref(), Some("High"));
    // A level the model does not offer counts as none.
    let stale = with_option(&selection, &held, "effort", json!("ultra"));
    assert_eq!(summary(&controls(model, &stale)).as_deref(), Some("Medium"));
}

#[test]
fn the_effort_shows_as_bars_when_settings_ask_for_them() {
    let effort = |ids: &[&str], current: &str| Control {
        id: "effort".to_owned(),
        label: "Effort".to_owned(),
        levels: ids
            .iter()
            .map(|id| Level {
                id: (*id).to_owned(),
                label: (*id).to_owned(),
                description: None,
                is_default: false,
            })
            .collect(),
        is_reasoning: true,
        value: Some(json!(current)),
    };
    let (bars, word) = (json!({ "effortDisplay": "bars" }), json!({}));
    let ladder = ["low", "medium", "high", "max"];
    assert_eq!(effort_bars(&effort(&ladder, "medium"), &bars), Some((3, 2)));
    assert_eq!(effort_bars(&effort(&ladder, "medium"), &word), None);
    assert_eq!(effort_bars(&effort(&ladder, "max"), &bars), None);
    let from_off = ["off", "low", "high"];
    assert_eq!(effort_bars(&effort(&from_off, "off"), &bars), Some((2, 0)));
}
