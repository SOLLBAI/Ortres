use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{RpcError, RpcStream};

use super::prices::{
    Draft, FIELDS, Plan, Target, alias_cell, custom_models, errors, is_price_edit, price_cell,
};
use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

fn recorded_pools() -> (Vec<Pool>, i64) {
    let (places, now) = recorded_places();
    (pools::pools(pools::accounts(&places), now), now)
}

fn targets() -> Vec<Target> {
    recorded_configs()
        .iter()
        .map(|(id, label, config)| Target::read(id, label, Some(config), None))
        .collect()
}

fn typed(model: &str, values: &[(usize, &str)]) -> Draft {
    Draft {
        values: values
            .iter()
            .map(|(at, value)| (FIELDS[*at].key, (*value).to_owned()))
            .collect(),
        ..Draft::of(model)
    }
}

fn mapped(model: &str, alias: &str) -> Draft {
    Draft {
        alias: Some(alias.to_owned()),
        ..Draft::of(model)
    }
}

#[test]
fn one_login_on_two_servers_is_one_account() {
    let (pools, _) = recorded_pools();
    let codex = pools.iter().find(|pool| pool.driver == "codex").unwrap();
    assert_eq!(codex.accounts.len(), 1);
    assert_eq!(codex.accounts[0].places.len(), 2);
    assert_eq!(codex.windows[0].remaining_percent, 60);
    // Two of five hours remain, so even use would leave 40%.
    assert_eq!(codex.windows[0].pace, Some(Pace::Under));
}

#[test]
fn accounts_of_one_harness_share_a_bar() {
    let (pools, now) = recorded_pools();
    let claude = pools
        .iter()
        .find(|pool| pool.driver == "claudeAgent")
        .unwrap();
    assert_eq!(claude.accounts.len(), 2);
    let session = claude
        .windows
        .iter()
        .find(|window| window.kind == Kind::Session)
        .unwrap();
    assert_eq!(session.remaining_percent, 55);
    assert_eq!(session.resets.len(), 2);
    assert!(session.resets[0].at < session.resets[1].at);
    assert_eq!(
        copy::resets_in(session.resets[0].at, now, Resets::Refill),
        "↻ 1h 10m"
    );
}

#[test]
fn harnesses_without_numbers_give_a_link_or_a_notice() {
    let (places, _) = recorded_places();
    assert_eq!(pools::links(&places)[0].url, "https://example.com/usage");
    let notices = pools::notices(&places);
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains(copy::READ_FAILED))
    );
}

#[test]
fn a_reset_says_how_long_it_takes() {
    let in_style = |ms, style| copy::resets_in(ms, 0, style);
    assert_eq!(in_style(0, Resets::Full), "resets now");
    assert_eq!(in_style(59_000, Resets::In), "Resets momentarily");
    assert_eq!(in_style(125 * 60_000, Resets::Full), "resets in 2h 5m");
    assert_eq!(in_style(25 * 3_600_000, Resets::In), "in 1d 1h");
}

#[test]
fn an_account_shows_its_initials() {
    assert_eq!(initials("dev@example.com"), "DE");
    assert_eq!(initials(""), "?");
    assert!(hue("dev@example.com") < 360.);
}

#[test]
fn price_fields_take_numbers_and_deletions_only() {
    for (previous, next) in [
        ("", "0,5"),
        ("1", "1e"),
        ("1e", "1e-6"),
        ("12", "2"),
        ("abc", "ac"),
        ("5", ""),
    ] {
        assert!(is_price_edit(previous, next), "{previous} to {next}");
    }
    for (previous, next) in [
        ("", "a"),
        ("1", "1.2.3"),
        ("1", "-1"),
        ("", "e5"),
        ("12", "a"),
    ] {
        assert!(!is_price_edit(previous, next), "{previous} to {next}");
    }
}

#[test]
fn servers_that_differ_show_a_mixed_cell() {
    let targets = targets();
    assert_eq!(
        price_cell(&targets, "claude-opus-4-8", &FIELDS[0]).placeholder,
        copy::MIXED
    );
    assert_eq!(
        price_cell(&targets, "claude-opus-4-8", &FIELDS[1]).value,
        "25"
    );
    assert_eq!(
        price_cell(&targets[..1], "claude-opus-4-8", &FIELDS[3]).placeholder,
        copy::INPUT_RATE
    );
    // The second server cannot map models.
    assert_eq!(
        alias_cell(&targets, "gpt-5.5-preview").placeholder,
        copy::UNAVAILABLE
    );
    assert_eq!(
        alias_cell(&targets[..1], "gpt-5.5-preview").value,
        "gpt-5.5"
    );
    assert_eq!(custom_models(&targets).len(), 3);
}

#[test]
fn a_save_sends_only_what_changed() {
    let target = &targets()[0];
    let plan = Plan::new(target, &[typed("claude-opus-4-8", &[(0, "6,5"), (2, "")])]);
    assert_eq!(
        plan.patch(),
        Some(json!({ "usagePriceOverrides": { "claude-opus-4-8": {
            "inputCostPerMillionTokens": 6.5, "outputCostPerMillionTokens": 25.0 } } }))
    );
    assert_eq!(
        Plan::new(target, &[typed("claude-opus-4-8", &[(0, "5.0")])]).patch(),
        None
    );
    let removed = Draft {
        is_removed: true,
        ..Draft::of("gpt-5.5-preview")
    };
    assert_eq!(
        Plan::new(target, &[removed]).patch(),
        Some(json!({ "usageModelAliases": { "gpt-5.5-preview": null } }))
    );
    // A model that counts as another one has no price of its own.
    assert_eq!(
        Plan::new(target, &[mapped("local-coder", "gpt-5.5")]).patch(),
        Some(json!({ "usagePriceOverrides": { "local-coder": null },
            "usageModelAliases": { "local-coder": "gpt-5.5" } }))
    );
}

#[test]
fn wrong_rows_say_why() {
    let target = &targets()[0];
    let error = |draft: Draft| {
        let id = draft.id.clone();
        Plan::new(target, &[draft]).errors.remove(&id)
    };
    assert_eq!(
        error(typed("local-coder", &[(0, "1e-")])).as_deref(),
        Some(copy::NON_NEGATIVE)
    );
    assert_eq!(
        error(typed("local-coder", &[(1, "")])),
        Some(copy::required("Output", "Workstation"))
    );
    assert_eq!(
        error(mapped("local-coder", "local-coder")).as_deref(),
        Some(copy::DIFFERENT_MODEL)
    );
    assert_eq!(
        error(mapped("gpt-5.5", "gpt-5.5-preview")),
        Some(copy::cycle("Workstation"))
    );
    assert_eq!(
        error(typed("gpt-5.5-preview", &[(0, "1")])),
        Some(copy::already_mapped("Workstation"))
    );
    let new = Draft {
        id: "new:0".to_owned(),
        is_new: true,
        ..typed("local-coder", &[(0, "1"), (1, "2")])
    };
    assert_eq!(
        errors(&targets(), &[new], false)
            .get("new:0")
            .map(String::as_str),
        Some(copy::HAS_ROW)
    );
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    config: Arc<Value>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({ "outcome": "reset" })) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn the_page_asks_for_new_limits_once_and_redeems_after_a_question(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        config: Arc::new(recorded_configs()[0].2.clone()),
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        cx.set_global(Live::with_data(Arc::new(data)));
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| LimitsScreen::new(cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        screen.refresh(true, cx);
        let places = screen.places(&environments(cx));
        let account = pools::accounts(&places).remove(0);
        let credits = account.limits.reset_credits.as_ref().unwrap();
        let redeem = account.redeem.as_ref().unwrap();
        let choice = credit_choices(credits, redeem, screen.now).remove(0);
        screen.asked = Some((account.key, choice));
        cx.notify();
    });
    window.run_until_parked();
    assert_eq!(server.calls.lock().unwrap().len(), 1);
    screen.update(window, |screen, cx| screen.redeem(cx));
    window.run_until_parked();
    let calls = server.calls.lock().unwrap();
    let methods: Vec<&str> = calls.iter().map(|(method, _)| method.as_str()).collect();
    assert_eq!(
        methods,
        ["server.refreshProviders", "provider.consumeResetCredit"]
    );
}

#[gpui_kit::test]
fn the_price_table_draws_and_takes_a_new_row(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (dialog, window) = cx.add_window_view(|_, cx| PriceDialog::recorded(targets(), cx));
    window.run_until_parked();
    dialog.update_in(window, |dialog, window, cx| dialog.add_row(window, cx));
    window.run_until_parked();
    window.simulate_input("own-model");
    window.run_until_parked();
    dialog.update(window, |dialog, cx| {
        assert!(dialog.has_row("own-model"));
        dialog.discard(cx);
        assert!(!dialog.has_row("own-model"));
    });
}
