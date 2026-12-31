use core::prelude::v1::test;

use serde_json::json;

use super::rules::*;
use super::*;

fn origin() -> Origin {
    let recorded = fixture();
    let row = |name: &str| Row::from(recorded[name].clone());
    Origin::of(&row("project"), &row("thread")).expect("a thread with a branch")
}

fn brief() -> String {
    fixture()["brief"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn every_different_line_is_a_task() {
    let brief = brief();
    let expected = [
        "Add wind speed",
        "Add rain amount",
        "Fix the flaky login test",
    ];
    assert_eq!(tasks(&brief), expected);
    assert!(tasks("  \n\n").is_empty());
}

#[test]
fn each_task_starts_a_thread_in_its_own_worktree() {
    let launches = origin().launches(&brief(), false);
    assert_eq!(launches.len(), 3);
    let first = &launches[0];
    assert_eq!(first["title"], "Add wind speed");
    assert_eq!(first["initialMessage"]["text"], "Add wind speed");
    let strategy = json!({ "type": "worktree", "baseRef": "main" });
    assert_eq!(first["workspaceStrategy"], strategy);
    assert_eq!(
        first["modelSelection"],
        fixture()["thread"]["modelSelection"]
    );
    assert_ne!(first["threadId"], launches[1]["threadId"]);
}

#[test]
fn one_agent_can_split_the_text_instead() {
    let launches = origin().launches(" Wind\nand rain ", true);
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0]["title"], "Parallel: Weather");
    let text = launches[0]["initialMessage"]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(text.ends_with("Feature:\nWind\nand rain"));
    assert_eq!(launches[0]["workspaceStrategy"]["type"], "root");
}

#[test]
fn a_thread_without_a_branch_has_nothing_to_start_from() {
    let mut thread = fixture()["thread"].clone();
    thread["branch"] = json!(null);
    let project = Row::from(fixture()["project"].clone());
    assert_eq!(Origin::of(&project, &Row::from(thread)), None);
}

fn choices() -> Vec<Repository> {
    repositories(&fixture()["folders"], "/work/weather/")
}

#[test]
fn only_repositories_can_be_taken_and_say_where_they_are() {
    let choices = choices();
    let places: Vec<_> = choices
        .iter()
        .map(|it| (it.name.as_str(), it.relative.as_deref()))
        .collect();
    let expected = [
        ("api", Some("api")),
        ("web", Some("apps/web")),
        ("shared", None),
    ];
    assert_eq!(places, expected);
    assert!(matches(&choices[1], " APPS ") && !matches(&choices[0], "web"));
    let folders = json!([{ "name": "api", "path": "C:\\work\\api", "state": "git" }]);
    let found = repositories(&folders, "C:\\work");
    assert_eq!(found[0].relative.as_deref(), Some("api"));
}

#[test]
fn all_repositories_are_taken_until_there_are_too_many() {
    let choices = choices();
    let all = selection(&choices, None);
    assert_eq!(
        (all.selected.len(), all.label.as_str()),
        (3, "All repositories")
    );
    let gone = ["/work/shared".to_owned(), "/work/gone".to_owned()];
    let one = selection(&choices, Some(&gone));
    assert_eq!(
        (one.selected.len(), one.label.as_str()),
        (1, "1 repository")
    );
    assert_eq!(selection(&choices, Some(&[])).label, "No repositories");
    let many: Vec<Repository> = (0..9)
        .map(|number| Repository {
            path: format!("/work/{number}"),
            name: number.to_string(),
            relative: None,
        })
        .collect();
    let none = selection(&many, None);
    assert!(none.needs_choice && none.selected.is_empty());
}

#[test]
fn ticking_keeps_the_projects_order() {
    let choices = choices();
    let shared = [choices[2].path.clone()];
    let next = toggled(&choices, &shared, &choices[0].path, true);
    assert_eq!(next, [choices[0].path.clone(), choices[2].path.clone()]);
    assert!(toggled(&choices, &shared, &choices[2].path, false).is_empty());
}

#[gpui_kit::test]
fn the_recorded_controls_draw(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&crate::theme::Theme::dark(), cx);
    });
    let (_, cx) = cx.add_window_view(Recorded::new);
    cx.run_until_parked();
}
