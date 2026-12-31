use std::sync::Arc;

use core::prelude::v1::test;
use ortres_shared::composer_trigger::detect_composer_trigger;
use serde_json::{Value, json};

use super::*;
use crate::screens::thread::composer::recorded::config;

fn place(config: &Arc<Value>) -> Place<'_> {
    Place {
        config: Some(config),
        cwd: Some("/work/ortres"),
        instance_id: Some("claudeAgent"),
        project_id: "p",
        pull_requests: &[],
        repository: None,
        show_skills: true,
        can_start_fresh: true,
        can_compact: true,
        compaction_blocked: None,
    }
}

fn typed(menu: &mut Menu, text: &str, place: &Place<'_>, now: i64) {
    let trigger = detect_composer_trigger(text, text.len()).unwrap();
    menu.track(trigger, place, now);
}

fn labels(menu: &Menu) -> Vec<&str> {
    menu.items.iter().map(|item| &*item.label).collect()
}

#[test]
fn a_slash_lists_commands_and_typing_narrows_them() {
    let config = Arc::new(config());
    let mut menu = Menu::default();
    typed(&mut menu, "/", &place(&config), 0);
    let all = labels(&menu).len();
    assert!(menu.has_items());
    typed(&mut menu, "/review", &place(&config), 0);
    assert!(labels(&menu).len() < all);
    assert!(matches!(menu.accept(), Some((_, Choice::Insert(text))) if text == "/review"));
}

#[test]
fn escape_closes_the_menu_until_another_word() {
    let config = Arc::new(config());
    let mut menu = Menu::default();
    typed(&mut menu, "/re", &place(&config), 0);
    menu.dismiss();
    typed(&mut menu, "/rev", &place(&config), 0);
    assert!(!menu.is_open());
    menu.leave();
    typed(&mut menu, "/rev", &place(&config), 0);
    assert!(menu.is_open());
}

#[test]
fn files_wait_for_a_pause_and_an_older_answer_is_not_accepted() {
    let config = Arc::new(config());
    let mut menu = Menu::default();
    let entry = |path: &str| json!({ "entries": [{ "path": path, "kind": "file" }] });
    typed(&mut menu, "@zz", &place(&config), 0);
    let (now, wait) = menu.poll(Some(&config), 0);
    assert!(now.is_empty());
    let later = wait.unwrap();
    let (mut asked, _) = menu.poll(Some(&config), later);
    let question = asked.pop().unwrap();
    menu.receive(question, Ok(entry("src/zz.rs")), later);
    menu.rebuild(&place(&config));
    assert_eq!(labels(&menu), ["zz.rs"]);
    assert!(menu.accept().is_some());
    typed(&mut menu, "@zzy", &place(&config), later);
    assert!(menu.accept().is_none());
}

#[test]
fn a_failed_search_says_so() {
    let config = Arc::new(config());
    let mut menu = Menu::default();
    typed(&mut menu, "@zz", &place(&config), 0);
    let (mut asked, _) = menu.poll(Some(&config), 10_000);
    let question = asked.pop().unwrap();
    menu.receive(question, Err("No such folder.".to_owned()), 10_000);
    menu.rebuild(&place(&config));
    assert_eq!(menu.empty_text, "No such folder.");
}

#[test]
fn the_highlight_goes_round() {
    let config = Arc::new(config());
    let mut menu = Menu::default();
    typed(&mut menu, "/", &place(&config), 0);
    let last = menu.items.len() - 1;
    menu.move_highlight(false);
    assert_eq!(menu.highlighted, last);
    menu.move_highlight(true);
    assert_eq!(menu.highlighted, 0);
}
