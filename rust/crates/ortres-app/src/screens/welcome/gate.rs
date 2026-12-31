//! Opens the welcome page on a fresh install, as `FirstRunGate.tsx` does: once, when the
//! server's welcome and lists show that nothing was set up yet.

use std::time::Duration;

use gpui_kit::component::notification::Notification;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use serde_json::{Value, json};

use super::{FirstRunDecision, FirstRunDecisionInput, strings};
use crate::live::commands::notify;
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// `FIRST_RUN_DECISION_TIMEOUT_MS`
const DECISION_TIMEOUT: Duration = Duration::from_millis(4_000);

/// The client setting that says setup is done, as the web app stores it.
pub const COMPLETED: &str = "onboardingCompletedAt";

struct Watcher {
    gate: Entity<Gate>,
}

impl Global for Watcher {}

/// The window of an import that leaving would drop.
struct Hold(AnyWindowHandle);

impl Global for Hold {}

pub fn hold(window: AnyWindowHandle, cx: &mut App) {
    cx.set_global(Hold(window));
}

pub fn release(cx: &mut App) {
    if cx.has_global::<Hold>() {
        cx.remove_global::<Hold>();
    }
}

/// Whether the page must stay, saying why when it must.
pub fn held(cx: &mut App) -> bool {
    let Some(window) = cx.try_global::<Hold>().map(|hold| hold.0) else {
        return false;
    };
    cx.defer(move |cx| {
        let note = Notification::info(strings::ONE_MOMENT).title(strings::FINISHING_SETUP);
        notify(window, note, cx);
    });
    true
}

/// Whether it is known that setup is not about to open over the home page.
pub fn passed(cx: &App) -> bool {
    cx.try_global::<Watcher>().is_none_or(|watcher| {
        let gate = watcher.gate.read(cx);
        gate.decided && !gate.wizard
    })
}

/// The home page is shown, the one setup opens over by itself.
pub fn arrived(cx: &mut App) {
    let Some(gate) = cx.try_global::<Watcher>().map(|it| it.gate.clone()) else {
        return;
    };
    if gate.read(cx).wizard {
        cx.defer(move |cx| {
            gate.update(cx, Gate::open_if_home);
        });
    }
}

/// What covers the app while it cannot be told whether this install is new.
pub fn recovery(theme: &Theme, cx: &App) -> Option<AnyElement> {
    let gate = cx.try_global::<Watcher>()?.gate.clone();
    if !gate.read(cx).stalled {
        return None;
    }
    let reload = Button::new("first-run-reload")
        .label(strings::RELOAD)
        .icon(gpui_kit::component::Icon::new(
            gpui_kit::assets::IconName::RefreshCw,
        ))
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Sm)
        .on_click(move |_, _, cx| gate.update(cx, Gate::reload));
    let message = v_flex()
        .items_center()
        .max_w(px(384.))
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(strings::STILL_CONNECTING),
        )
        .child(
            div()
                .mt_2()
                .text_sm()
                .text_center()
                .text_color(theme.colors.muted_foreground)
                .child(strings::COULD_NOT_CONFIRM),
        )
        .child(div().mt_5().child(reload));
    Some(
        h_flex()
            .flex_1()
            .size_full()
            .justify_center()
            .px_6()
            .child(message)
            .into_any_element(),
    )
}

struct Gate {
    welcome: Option<Value>,
    following: Option<Task<()>>,
    decided: bool,
    /// Setup should open, once the home page is shown.
    wizard: bool,
    stalled: bool,
    timer: Option<Task<()>>,
    _live: Subscription,
}

pub fn watch(cx: &mut App) {
    if cx.has_global::<Watcher>() {
        return;
    }
    let gate = cx.new(|cx| {
        let live = cx.observe_global::<Live>(Gate::check);
        let mut gate = Gate {
            welcome: None,
            following: None,
            decided: false,
            wizard: false,
            stalled: false,
            timer: None,
            _live: live,
        };
        gate.check(cx);
        gate
    });
    cx.set_global(Watcher { gate });
}

pub fn complete(cx: &mut App) -> Result<(), crate::live::PreferencesError> {
    let now = crate::screens::snooze::iso_from_ms(crate::live::commands::now_ms());
    live::save_preferences(cx, &[(COMPLETED, json!(now))])
}

impl Gate {
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.decided = true;
        self.following = None;
        self.timer = None;
        if std::mem::take(&mut self.stalled) {
            cx.refresh_windows();
        }
        // Deferred, so a decision to open setup is in place by then.
        crate::shell::open_home(cx);
    }

    fn open_if_home(&mut self, cx: &mut Context<Self>) {
        if self.wizard && crate::shell::at_home(cx) {
            self.wizard = false;
            crate::shell::navigate("/welcome", cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(data) = Live::get(cx).and_then(Live::data) {
            data.retry(None);
        }
        self.following = None;
        self.timer = None;
        self.stalled = false;
        cx.refresh_windows();
        self.check(cx);
    }

    fn start_timer(&mut self, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.timer = Some(cx.spawn(async move |gate, cx| {
            cx.background_executor().timer(DECISION_TIMEOUT).await;
            let _ = gate.update(cx, |gate: &mut Self, cx| {
                if !gate.decided {
                    gate.stalled = true;
                    cx.refresh_windows();
                }
            });
        }));
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if self.decided {
            return;
        }
        let Some(live) = Live::get(cx) else {
            return;
        };
        if !live.preferences().values()[COMPLETED].is_null() {
            self.settle(cx);
            return;
        }
        let (config, shell) = (live.server_config(), live.shell());
        self.start_timer(cx);
        let (Some(config), Some(shell)) = (config, shell) else {
            return;
        };
        if self.following.is_none() {
            self.following = Some(live::follow(
                cx,
                "subscribeServerLifecycle",
                json!({}),
                |gate: &mut Self, event, cx| {
                    if event["type"] == "welcome" {
                        gate.welcome = Some(event["payload"].clone());
                        gate.check(cx);
                    }
                },
                |_, _, _| {},
            ));
        }
        let Some(snapshot) = &shell.snapshot else {
            return;
        };
        let welcome = self.welcome.as_ref();
        let text = |key: &str| welcome.and_then(|welcome| welcome[key].as_str());
        let created = |key: &str| welcome.is_some_and(|welcome| welcome[key] == true);
        let environment = config["environment"]["environmentId"].as_str();
        let id = environment.unwrap_or_default().to_owned();
        let projects: Vec<_> = snapshot
            .projects
            .iter()
            .map(|row| {
                let root = row.str("workspaceRoot").unwrap_or_default().to_owned();
                (id.clone(), root, row.id().to_owned())
            })
            .collect();
        let threads: Vec<_> = snapshot
            .threads
            .iter()
            .map(|row| {
                let project = row.str("projectId").unwrap_or_default().to_owned();
                let ran = row.get("latestTurn").is_some_and(|turn| !turn.is_null());
                (id.clone(), project, row.id().to_owned(), ran)
            })
            .collect();
        let bootstrap_thread_project = text("bootstrapThreadId").and_then(|thread| {
            threads
                .iter()
                .find(|(_, _, id, _)| id == thread)
                .map(|(_, project, ..)| project.as_str())
        });
        let ready = welcome.is_some() && text("bootstrapStatus") != Some("pending");
        let input = FirstRunDecisionInput {
            enabled: true,
            hydrated: true,
            completed: false,
            bootstrapped: true,
            authoritative: true,
            workspace_authoritative: true,
            workspace_provenance_authoritative: ready,
            catalog_ready: true,
            server_config_available: true,
            workspace_fresh: super::is_fresh_first_run_workspace(
                environment,
                config["cwd"].as_str(),
                text("bootstrapProjectId"),
                created("bootstrapProjectCreated"),
                &projects,
                text("bootstrapThreadId"),
                created("bootstrapThreadCreated"),
                &threads,
                bootstrap_thread_project,
            ),
            project_count: projects.len(),
            thread_count: threads.len(),
        };
        let (decision, persist) = super::resolve_first_run_decision(&input);
        if decision == FirstRunDecision::Pending {
            return;
        }
        self.settle(cx);
        if decision == FirstRunDecision::Wizard {
            self.wizard = true;
            // Deferred: the shell may be in the middle of being built.
            let gate = cx.entity();
            cx.defer(move |cx| gate.update(cx, Gate::open_if_home));
        } else if persist {
            // Deferred: saving notifies the observers, this one among them.
            cx.defer(|cx| {
                let _ = complete(cx);
            });
        }
    }
}
