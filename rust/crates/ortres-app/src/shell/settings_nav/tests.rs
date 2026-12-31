use core::prelude::v1::test;
use std::collections::BTreeSet;

use super::model::{self, Availability, GROUPS};
use crate::shell::registry::{self, MenuPlacement};

#[test]
fn the_sidebar_holds_the_entries_the_registry_lists() {
    let listed: BTreeSet<(&str, &str)> = registry::SCREENS
        .iter()
        .flat_map(|screen| screen.menus.iter())
        .filter(|entry| entry.placement == MenuPlacement::SettingsNav)
        .map(|entry| (entry.group.unwrap_or_default(), entry.label))
        .collect();
    let shown: BTreeSet<(&str, &str)> = GROUPS
        .iter()
        .flat_map(|group| {
            group.paths.iter().map(|path| {
                assert!(path.starts_with("/settings/"), "{path}");
                (group.heading, model::label(path).unwrap_or_default())
            })
        })
        .collect();
    assert_eq!(shown, listed);
}

#[test]
fn a_page_without_an_entry_lights_its_parent() {
    assert!(model::is_active(
        "/settings/diagnostics",
        "/settings/maintenance"
    ));
    assert!(model::is_active("/settings/chat", "/settings/chat"));
    assert!(!model::is_active("/settings/chat-more", "/settings/chat"));
}

#[test]
fn search_puts_the_named_setting_first_and_hides_what_is_not_offered() {
    let all = Availability {
        environment: true,
        secret_providers: false,
        fast_worktree_checkout: true,
        text_generators: true,
    };
    let found = model::search("default MODEL", all);
    assert_eq!(found[0].title, "Default model");
    assert_eq!(found[0].path, "/settings/threads");
    assert!(model::search("zzzz-no-such-setting", all).is_empty());
    assert!(
        model::search("secret", all)
            .iter()
            .all(|found| found.path != "/settings/secrets")
    );
}
