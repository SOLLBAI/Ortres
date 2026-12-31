use core::prelude::v1::test;

use serde_json::{Value, json};

use super::*;

fn recorded() -> Vec<Value> {
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
    recorded["providers"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn codex(state: Value) -> Value {
    json!({
        "instanceId": "codex", "driver": "codex", "enabled": true,
        "version": "2", "updateState": state,
    })
}

#[test]
fn offers_only_what_one_command_updates() {
    let offered: Vec<String> = candidates(&recorded())
        .into_iter()
        .map(|candidate| candidate.driver)
        .collect();
    assert_eq!(offered, ["codex", "claudeAgent"]);
}

#[test]
fn says_what_runs_and_how_it_ended() {
    let none = HashSet::new();
    let running = [codex(json!({ "status": "running" }))];
    let shown = pill(&running, "", &none).map(|pill| (pill.tone, pill.title));
    assert_eq!(shown, Some((Tone::Loading, "Updating Codex".to_owned())));

    let done = [codex(
        json!({ "status": "succeeded", "finishedAt": "2026-12-30T10:00:00.000Z" }),
    )];
    let shown = pill(&done, "", &none);
    assert_eq!(
        shown.as_ref().map(|pill| pill.title.as_str()),
        Some("Codex updated: v2")
    );
    let dismissed = shown.map(|pill| pill.dismiss).unwrap_or_default();
    assert_eq!(pill(&done, "", &dismissed.into_iter().collect()), None);
    // Finished before the app looked.
    assert_eq!(pill(&done, "2026-12-31T00:00:00.000Z", &none), None);
}

#[test]
fn sums_up_a_run() {
    let candidate = Candidate {
        driver: "codex".to_owned(),
        instance_id: "codex".to_owned(),
    };
    let done = json!({ "providers": [codex(json!({ "status": "succeeded" }))] });
    let ok = outcome(&candidate, Ok(&done));
    let failed = outcome(&candidate, Err("Offline".to_owned()));
    assert_eq!(
        summary(std::slice::from_ref(&ok)),
        (
            true,
            "Provider updated".to_owned(),
            "New sessions will use the updated provider.".to_owned()
        )
    );
    assert_eq!(
        summary(&[ok, failed]),
        (
            false,
            "1 of 2 provider updates failed".to_owned(),
            "Codex: Offline".to_owned()
        )
    );
}
