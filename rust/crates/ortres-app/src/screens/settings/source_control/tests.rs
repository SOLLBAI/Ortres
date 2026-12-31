use core::prelude::v1::test;

use serde_json::{Value, json};

use super::rules::*;
use super::*;

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap()
}

fn host(kind: &str) -> Value {
    let recorded = recorded();
    let hosts = list(&recorded["discovery"], "sourceControlProviders");
    let host = hosts.iter().find(|host| host["kind"] == kind);
    host.unwrap().clone()
}

fn line(item: &Value) -> String {
    match summary(item) {
        Summary::Text(line) => line,
        Summary::SignedIn { account, .. } => format!("signed in: {account:?}"),
    }
}

#[test]
fn a_host_says_why_it_cannot_be_used() {
    let github = host("github");
    assert_eq!(line(&github), "signed in: Some(\"dev@example.invalid\")");
    assert_eq!(dot(&github), Dot::Good);
    assert!(line(&host("gitlab")).starts_with("GitLab is not authenticated on this server."));
    // Bitbucket has no tool, so there is nothing to sign in with on the server.
    assert_eq!(
        line(&host("bitbucket")),
        "Available. Add a Bitbucket access token in Settings."
    );
    let mut off = github.clone();
    off["auth"]["status"] = json!("unauthenticated");
    assert_eq!(line(&off), "Every GitHub host is turned off.");
    let mut unknown = github;
    unknown["auth"]["status"] = json!("unknown");
    assert!(line(&unknown).starts_with("Could not verify GitHub."));
}

#[test]
fn logins_are_grouped_by_host() {
    let groups = host_logins(&host("github")["auth"]);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].active.as_deref(), Some("dev@example.invalid"));
    assert_eq!(groups[0].usable.len(), 2);
    assert_eq!(groups[0].broken.len(), 1);
    assert_eq!(groups[1].usable, ["team@example.invalid"]);
    assert_eq!(groups[1].variable.as_deref(), Some("GH_ENTERPRISE_TOKEN"));
}

#[test]
fn a_host_that_is_on_and_follows_the_active_login_has_no_entry() {
    let hosts = json!({ "a": { "enabled": true, "account": "x" }, "b": { "enabled": false } });
    assert_eq!(
        next_hosts(&hosts, "a", None, Some(None)),
        json!({ "b": { "enabled": false } })
    );
    assert_eq!(
        next_hosts(&hosts, "a", Some(false), None)["a"],
        json!({ "enabled": false, "account": "x" })
    );
    assert_eq!(
        next_hosts(&hosts, "b", Some(true), None),
        json!({ "a": { "enabled": true, "account": "x" } })
    );
}

#[test]
fn a_new_token_leaves_the_marks_of_the_others() {
    let tokens = json!({ "one": { "valueRedacted": true } });
    let next = with_entry(&tokens, "two", json!("new"));
    assert_eq!(
        next,
        json!({ "one": { "valueRedacted": true }, "two": "new" })
    );
    assert!(is_stored(&next["one"]) && !is_stored(&json!("")) && !is_stored(&Value::Null));
}

#[test]
fn only_github_is_offered_until_it_is_chosen() {
    let settings = json!({ "offeredSourceControlProviders": { "gitlab": true } });
    assert!(is_offered(&settings, "github") && is_offered(&settings, "gitlab"));
    assert!(!is_offered(&settings, "bitbucket"));
}

#[test]
fn a_project_keeps_its_first_scope_when_another_is_added() {
    let recorded = recorded();
    let answer = &recorded["trackers"];
    let bindings = bindings(answer);
    let linear = trackers(answer)[0];
    let scopes = bound(linear, bindings.get("project-one"));
    assert_eq!(scopes, ["WEB", "APP"]);
    assert_eq!(scope_names(linear, &scopes), "Website, App");
    assert_eq!(
        bind_input("project-one", linear, &scopes, "NEW"),
        json!({
            "projectId": "project-one",
            "binding": { "tracker": "linear", "scope": "WEB", "additionalScopes": ["APP", "NEW"] },
        })
    );
    assert_eq!(
        bind_input("project-one", linear, &["WEB".to_owned()], "WEB"),
        json!({ "projectId": "project-one", "binding": null })
    );
    let mut second = linear.clone();
    second["accountId"] = json!("two");
    assert!(bound(&second, bindings.get("project-one")).is_empty());
    assert_eq!(
        bind_input("project-one", &second, &["WEB".to_owned()], "WEB")["accountId"],
        "two"
    );
}

#[test]
fn a_tracker_says_what_is_missing() {
    let recorded = recorded();
    let answer = &recorded["trackers"];
    let bindings = bindings(answer);
    let lines: Vec<String> = trackers(answer)
        .iter()
        .map(|tracker| tracker_summary(tracker, &bindings))
        .collect();
    assert_eq!(
        lines,
        [
            "Connected as dev@example.invalid · 1 project linked",
            "Not connected. Add a api token to list its issues.",
        ]
    );
}

#[test]
fn a_model_of_its_own_starts_with_the_one_in_use() {
    let config = recorded()["config"].take();
    let in_use = config["settings"]["textGenerationModelSelection"].clone();
    assert_eq!(seed(&config, &[&Value::Null, &in_use], true), Some(in_use));
    let gone = json!({ "instanceId": "old", "model": "x" });
    let first = json!({ "instanceId": "codex", "model": "example-large" });
    assert_eq!(seed(&config, &[&gone], true), Some(first));
    assert_eq!(seed(&json!({}), &[&gone], true), None);
}

#[gpui_kit::test]
fn the_page_draws_with_every_part_open(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(SourceControlScreen::recorded);
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        screen.is_advanced_open = true;
        screen.open.insert("bitbucket".to_owned());
        screen.open.insert("vikunja/".to_owned());
        screen.sign_ins.insert(
            "github".to_owned(),
            SignIn::Waiting {
                code: "ABCD-1234".to_owned(),
                url: "https://example.com".to_owned(),
                expires: 0,
            },
        );
        cx.notify();
    });
    window.run_until_parked();
    assert!(screen.read_with(window, |screen, _| screen.form.has("host:github")));
}
