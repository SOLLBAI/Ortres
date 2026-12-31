//! What the banners say, read from the thread and the provider, and what their buttons do.

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::*;
use ortres_client::provider_skills::{find_provider, text};
use ortres_client::store::{Row, ThreadProjection};
use ortres_client::thread_workflows::{is_active_run, provider_session, run_status, turn_supports};
use ortres_shared::date_time::local_wall_ms;
use ortres_shared::orchestration_timing::parse_time_ms;
use serde_json::{Value, json};

use super::strings as copy;
use crate::data::StreamWatch;
use crate::screens::thread::composer::draft::Notice;
use crate::screens::thread::composer::state::{Composer, now_ms, preference};
use crate::screens::thread::composer::submit::capability;
use crate::screens::thread::git::checkout::Checkout;

const CHATGPT_LIMIT_CODE: &str = "subscription_sharing_usage_limit_exceeded";
const WORKSPACE_LIMIT_CODE: &str = "subscription_sharing_workplace_individual_usage_limit_exceeded";

/// Banners closed for as long as the app runs, by key.
#[derive(Default)]
struct Dismissed(HashSet<String>);

impl Global for Dismissed {}

/// `threadErrorSummary` of the run that failed last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadError {
    pub message: String,
    pub class: Option<String>,
    pub code: Option<String>,
    pub reset_at: Option<String>,
    pub run_id: Option<String>,
    pub stopped_at: Option<String>,
}

impl ThreadError {
    pub fn is_usage_limit(&self) -> bool {
        self.class.as_deref() == Some("usage_limit")
    }

    pub fn is_workspace_limit(&self) -> bool {
        self.code.as_deref() == Some(WORKSPACE_LIMIT_CODE)
    }

    pub fn is_chatgpt_limit(&self) -> bool {
        self.is_workspace_limit() || self.code.as_deref() == Some(CHATGPT_LIMIT_CODE)
    }

    /// `getThreadErrorBannerMessage`
    pub fn words(&self) -> String {
        let payload: Option<Value> = serde_json::from_str(&self.message).ok();
        let nested = payload.as_ref().and_then(|payload| {
            let message = payload.get("error")?.get("message")?.as_str()?;
            (!message.trim().is_empty()).then(|| message.to_owned())
        });
        nested.unwrap_or_else(|| self.message.clone())
    }
}

/// `presentRunStop`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStop {
    pub is_unresponsive: bool,
    pub run_id: String,
    pub requested_at: Option<i64>,
}

#[derive(Default)]
pub struct Banners {
    pub(super) error: Option<ThreadError>,
    pub(super) stop: Option<RunStop>,
    pub(super) goal: Option<Value>,
    pub(super) extensions: Vec<String>,
    pub(super) can_switch: bool,
    /// The thread was written in after its first message.
    follow_up_sent: bool,
    any_run_started: bool,
    follows_setup: bool,
    is_preparing: bool,
    setup: Option<StreamWatch>,
    asked_setup: bool,
    pub(super) shows_details: bool,
    pub(super) refreshing: bool,
    pub(super) changing_recovery: bool,
    pub(super) force_stopping: bool,
    pub(super) checkout: Option<(Entity<Checkout>, Subscription)>,
    /// The branch mismatch whose banner has shown, by thread and both branches.
    pub(super) mismatch_shown: Option<String>,
    pub(super) restoring: bool,
    /// Holds "Stopping..." on the background work until the button can be pressed again.
    pub(super) stopping_background: Option<Task<()>>,
    /// Draws again every second while a duration on screen grows.
    tick: Option<Task<()>>,
    pub(super) away: super::offline::Away,
}

fn time(row: &Row, key: &str) -> i64 {
    row.str(key).and_then(parse_time_ms).unwrap_or(i64::MIN)
}

/// `latestExecutedRun`: held queues can run out of order; unfinished runs count as latest.
pub(in crate::screens::thread) fn latest_executed_run(
    projection: &ThreadProjection,
) -> Option<&Row> {
    let executed = projection.runs.iter().filter(|run| match run_status(run) {
        "queued" => false,
        "cancelled" => run.str("startedAt").is_some(),
        _ => true,
    });
    executed.max_by_key(|run| {
        let ended = run.str("completedAt").and_then(parse_time_ms);
        let ordinal = run.get("ordinal").and_then(Value::as_i64);
        (ended.unwrap_or(i64::MAX), ordinal)
    })
}

pub(super) fn thread_error(projection: &ThreadProjection) -> Option<ThreadError> {
    let run = latest_executed_run(projection);
    let instance = projection.thread.str("providerInstanceId");
    let mut sessions = projection.provider_sessions.iter();
    let session = sessions.rfind(|session| session.str("providerInstanceId") == instance);
    let session_error = session.and_then(|session| session.str("lastError"));
    let failed = run.filter(|run| run_status(run) == "failed");
    let item = failed.and_then(|run| {
        let errors = projection.turn_items.iter().filter(|item| {
            item.str("type") == Some("error")
                && item.str("status") == Some("failed")
                && item.str("runId") == Some(run.id())
                && item.str("nodeId") == run.str("rootNodeId")
        });
        errors.max_by_key(|item| {
            let ordinal = item.get("ordinal").and_then(Value::as_i64);
            (time(item, "updatedAt"), ordinal, item.id().to_owned())
        })
    });
    let failure = item.and_then(|item| item.get("failure"));
    let message = failure.and_then(|failure| text(failure, "message"));
    // A later error of the session is about something else than the run's failure.
    let current = failure.filter(|_| session_error.is_none() || session_error == message);
    let field = |key| Some(text(current?, key)?.to_owned());
    Some(ThreadError {
        message: session_error.or(message)?.to_owned(),
        class: field("class"),
        code: field("code"),
        reset_at: field("resetAt"),
        run_id: failed.map(|run| run.id().to_owned()),
        stopped_at: failed.and_then(|run| run.str("completedAt").map(str::to_owned)),
    })
}

pub(super) fn run_stop(projection: &ThreadProjection) -> Option<RunStop> {
    let ordinal = |run: &&Row| run.get("ordinal").and_then(Value::as_i64);
    let runs = || projection.runs.iter();
    let active = runs().filter(|run| is_active_run(run)).max_by_key(ordinal);
    let latest = || {
        runs()
            .filter(|run| run_status(run) != "queued")
            .max_by_key(ordinal)
    };
    let run = active.or_else(latest)?;
    let mut request = None;
    for item in projection.turn_items.iter() {
        if item.str("runId") != Some(run.id()) {
            continue;
        }
        match item.str("type") {
            Some("run_interrupt_result") => return None,
            Some("run_interrupt_request") => request = Some(item),
            _ => {}
        }
    }
    let request = request?;
    let is_unresponsive = request.str("unresponsiveAt").is_some();
    if active.is_none() && !is_unresponsive {
        return None;
    }
    let requested_at = request
        .str("startedAt")
        .or_else(|| request.str("updatedAt"));
    Some(RunStop {
        is_unresponsive,
        run_id: run.id().to_owned(),
        requested_at: requested_at.and_then(parse_time_ms),
    })
}

impl Banners {
    pub fn read(&mut self, projection: &ThreadProjection) {
        self.error = thread_error(projection);
        self.stop = run_stop(projection);
        let active = projection.thread.str("activeProviderThreadId");
        let mut threads = projection.provider_threads.iter();
        let provider_thread = threads.find(|thread| Some(thread.id()) == active);
        let goal = provider_thread.and_then(|thread| thread.get("goal"));
        self.goal = goal.filter(|goal| goal.is_object()).cloned();
        let session = provider_session(projection, None);
        let running = session.filter(|session| session.str("status") != Some("stopped"));
        let statuses = running.and_then(|session| session.get("extensionStatuses")?.as_array());
        let statuses = statuses.into_iter().flatten();
        self.extensions = statuses
            .filter_map(|status| Some(text(status, "text")?.to_owned()))
            .collect();
        self.can_switch = turn_supports(session, "supportsProviderSwitchingViaHandoff");
        let messages = projection.visible_turn_items.iter();
        let messages = messages.filter(|row| row.item.str("type") == Some("user_message"));
        self.follow_up_sent = messages.take(2).count() > 1;
        let mut runs = projection.runs.iter();
        self.any_run_started = runs.any(|run| run.str("startedAt").is_some());
        let mut runs = projection.runs.iter();
        self.is_preparing = runs.any(|run| run_status(run) == "preparing");
        self.follows_setup = self.is_preparing || projection.thread.str("worktreePath").is_some();
        if self.stop.is_none() {
            self.force_stopping = false;
        }
    }
}

/// `resolveVisibleWorktreeSetup`, for a snapshot as the server sent it.
pub(super) fn shows_setup(snapshot: &Value, follow_up_sent: bool, any_run_started: bool) -> bool {
    let stages = snapshot.get("stages").and_then(Value::as_array);
    let mut stages = stages.into_iter().flatten();
    match text(snapshot, "phase") {
        Some("running") => true,
        _ if follow_up_sent => false,
        Some("done") => {
            !any_run_started || stages.any(|stage| text(stage, "status") == Some("failed"))
        }
        phase => phase.is_some(),
    }
}

/// What the provider's banner says.
#[derive(Debug, PartialEq, Eq)]
pub struct ProviderStatus {
    pub key: String,
    pub instance_id: String,
    pub name: String,
    pub title: String,
    pub message: String,
    pub is_warning: bool,
    pub has_setup: bool,
}

/// `getProviderStatusBannerKey`, `getProviderStatusMessage` and the title of the banner.
pub fn provider_status(provider: &Value) -> Option<ProviderStatus> {
    let status = text(provider, "status")?;
    if status == "disabled" {
        return None;
    }
    let field = |key| text(provider, key);
    let auth = provider.get("auth").and_then(|auth| text(auth, "status"));
    let is_installed = provider.get("installed") == Some(&Value::Bool(true));
    let is_unauthenticated = status == "error" && auth == Some("unauthenticated");
    let advisory = provider.get("compatibilityAdvisory");
    let incompatible = advisory.filter(|advisory| {
        let compatibility = text(advisory, "status");
        !is_unauthenticated
            && (compatibility == Some("broken")
                || (status == "ready" && compatibility == Some("unsupported")))
    });
    let driver = field("driver").unwrap_or_default();
    if incompatible.is_none()
        && (status == "ready"
            // Antigravity checks its sign-in only when a session starts.
            || (driver == "antigravity"
                && is_installed
                && status == "warning"
                && auth == Some("unknown")))
    {
        return None;
    }
    let instance_id = field("instanceId")?;
    let name = field("displayName").map(str::trim);
    let name = name.filter(|name| !name.is_empty()).unwrap_or(driver);
    let version = field("version").unwrap_or_default();
    let is_broken = incompatible.is_some_and(|held| text(held, "status") == Some("broken"));
    let title = if is_unauthenticated {
        format!("{name} is unauthenticated")
    } else if is_broken {
        format!("{name} {version} is known to be broken")
    } else if incompatible.is_some() {
        format!("{name} {version} is unsupported")
    } else {
        format!("{name} provider status")
    };
    let can = |key| {
        let setup = provider.get("setup");
        setup.and_then(|setup| setup.get(key)) == Some(&Value::Bool(true))
    };
    let has_setup = driver == "antigravity" || can("canAuthenticate") || can("canInstall");
    let known = incompatible.and_then(|held| text(held, "message"));
    let message = match known.or_else(|| field("message")) {
        Some(message) => message.to_owned(),
        None if !is_installed && has_setup => {
            format!("Open provider setup to install {name} on this environment.")
        }
        None if auth == Some("unauthenticated") => match (has_setup, driver) {
            (true, "antigravity") => "Open provider setup to sign in with Google.".to_owned(),
            (true, _) => "Open provider setup to sign in.".to_owned(),
            (false, _) => "Sign in via the CLI to authenticate again.".to_owned(),
        },
        None => match status {
            "ready" => "No models are available for this provider.".to_owned(),
            "error" => format!("{name} provider is unavailable."),
            _ => format!("{name} provider has limited availability."),
        },
    };
    let key = [
        instance_id,
        status,
        auth.unwrap_or_default(),
        version,
        &message,
    ]
    .join("\u{0}");
    Some(ProviderStatus {
        key,
        instance_id: instance_id.to_owned(),
        name: name.to_owned(),
        title,
        message,
        is_warning: !is_broken && (status == "warning" || incompatible.is_some()),
        has_setup,
    })
}

/// What the usage-limit banner offers.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovery {
    pub can_schedule: bool,
    pub resumes: bool,
    pub is_snoozed: bool,
    pub reset_passed: bool,
    pub description: String,
}

/// `limitRecoveryScheduleState` and the description of `usageLimitRecoveryBannerItem`.
pub fn recovery(
    error: &ThreadError,
    thread: &Row,
    request_pending: bool,
    now: i64,
    clock: impl Fn(i64) -> String,
) -> Recovery {
    let at = |text: Option<&str>| text.and_then(parse_time_ms);
    let reset = at(error.reset_at.as_deref());
    let stopped = at(error
        .stopped_at
        .as_deref()
        .or_else(|| thread.str("updatedAt")));
    let snoozed_until = at(thread.str("snoozedUntil"));
    let can_schedule = thread.str("settledOverride") != Some("settled")
        && !request_pending
        && reset
            .zip(stopped)
            .is_some_and(|(reset, stopped)| reset > stopped);
    let held = thread.get("limitRecovery").filter(|held| {
        text(held, "runId") == error.run_id.as_deref()
            && error.reset_at.is_some()
            && text(held, "resetAt") == error.reset_at.as_deref()
    });
    let is_on = |key| held.and_then(|held| held.get(key)) == Some(&Value::Bool(true));
    let resumes = can_schedule && is_on("autoResume");
    let reset_passed = reset.is_some_and(|reset| reset <= now);
    let resumes_at = reset.map(|reset| reset.max(snoozed_until.unwrap_or(reset)));
    let description = match (reset, resumes_at) {
        (Some(_), Some(at)) if resumes && at > now => format!("Resumes {}", clock(at)),
        (Some(reset), _) if reset_passed => format!("Reset {}", clock(reset)),
        (Some(reset), _) => format!("Resets {}", clock(reset)),
        _ => copy::NO_RESET.to_owned(),
    };
    Recovery {
        can_schedule,
        resumes,
        is_snoozed: is_on("snooze") && snoozed_until == reset && !reset_passed,
        reset_passed,
        description,
    }
}

/// `formatUpcomingTimestamp`, for two times of this computer's clock.
pub(super) fn upcoming(wall: i64, today: i64, is_24_hour: bool) -> String {
    const DAY: i64 = 86_400_000;
    let minutes = wall.rem_euclid(DAY) / 60_000;
    let (hour, minute) = (minutes / 60, minutes % 60);
    let time = if is_24_hour {
        format!("{hour:02}:{minute:02}")
    } else {
        let half = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
    };
    match wall.div_euclid(DAY) - today.div_euclid(DAY) {
        0 => time,
        1 => format!("tomorrow at {time}"),
        days => {
            // Civil date of a day number, after Howard Hinnant.
            let day = today.div_euclid(DAY) + days + 719_468;
            let of_era = day.rem_euclid(146_097);
            let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
            let of_year = of_era - (365 * year + year / 4 - year / 100);
            let shifted = (5 * of_year + 2) / 153;
            let date = of_year - (153 * shifted + 2) / 5 + 1;
            let month = if shifted < 10 {
                shifted + 3
            } else {
                shifted - 9
            };
            format!("{month}/{date} {time}")
        }
    }
}

impl Composer {
    pub(super) fn is_dismissed(&self, key: &str, cx: &App) -> bool {
        let dismissed = cx.try_global::<Dismissed>();
        dismissed.is_some_and(|dismissed| dismissed.0.contains(key))
    }

    pub(super) fn dismiss_banner(&mut self, key: String, cx: &mut Context<Self>) {
        cx.default_global::<Dismissed>().0.insert(key);
        cx.notify();
    }

    pub(super) fn error_key(&self, error: &ThreadError) -> String {
        [
            self.thread_id().unwrap_or_default(),
            error.run_id.as_deref().unwrap_or_default(),
            &error.message,
        ]
        .join("\u{0}")
    }

    pub(super) fn provider_status(&self, cx: &App) -> Option<ProviderStatus> {
        let (config, selection) = (self.config(cx)?, self.selection(cx)?);
        let provider = find_provider(&config, text(&selection, "instanceId")?)?;
        provider_status(provider)
    }

    pub(super) fn thread_shell(&self) -> Option<Row> {
        let snapshot = self.shell.as_ref()?.snapshot.as_ref()?;
        let mut threads = snapshot.threads.iter();
        let id = self.thread_id()?;
        threads.find(|thread| thread.id() == id).cloned()
    }

    pub(super) fn limit_recovery(&self, cx: &App) -> Option<(ThreadError, Recovery)> {
        let error = self.banners.error.clone()?;
        let is_limit = error.is_usage_limit() && error.run_id.is_some();
        let thread = self.thread_shell().filter(|_| is_limit)?;
        let is_24_hour =
            preference(cx, "timestampFormat").and_then(Value::as_str) == Some("24-hour");
        let now = now_ms();
        let clock = |at: i64| {
            let wall = |ms| local_wall_ms(ms).unwrap_or(ms);
            upcoming(wall(at), wall(now), is_24_hour)
        };
        let recovery = recovery(&error, &thread, self.info.request_pending, now, clock);
        Some((error, recovery))
    }

    pub(super) fn change_recovery(
        &mut self,
        key: &'static str,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(error) = self.banners.error.clone() else {
            return;
        };
        if self.banners.changing_recovery {
            return;
        }
        if let Some(refusal) = self.refusal(cx) {
            self.report(refusal, window, cx);
            return;
        }
        self.banners.changing_recovery = true;
        cx.notify();
        let mut update = json!({ "runId": error.run_id, "resetAt": error.reset_at });
        update[key] = Value::Bool(on);
        let fields = json!({ "limitRecovery": update });
        self.command(
            cx,
            "thread.metadata.update",
            fields,
            move |this, result, window, cx| {
                this.banners.changing_recovery = false;
                cx.notify();
                if let Err(error) = result {
                    let title = if key == "snooze" {
                        copy::SNOOZE_FAILED
                    } else {
                        copy::RESUME_FAILED
                    };
                    let notice = Notice::error(title).detail(error.to_string());
                    this.report(notice, window, cx);
                }
            },
        );
    }

    pub(super) fn can_force_stop(&self, cx: &App) -> bool {
        let config = self.config(cx);
        capability(config.as_deref(), "threadForceStop") == Some(&Value::Bool(true))
            && self.can_operate(cx)
    }

    pub(super) fn force_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let thread_id = self.thread_id().map(str::to_owned);
        let (Some(stop), Some(thread_id)) = (self.banners.stop.clone(), thread_id) else {
            return;
        };
        if self.banners.force_stopping {
            return;
        }
        if let Some(refusal) = self.refusal(cx) {
            self.report(refusal, window, cx);
            return;
        }
        self.banners.force_stopping = true;
        cx.notify();
        let payload = json!({ "threadId": thread_id, "runId": stop.run_id });
        self.ask(
            cx,
            |data| async move {
                let method = "orchestration.forceStopThread";
                Ok(data.call(None, method, payload).await?)
            },
            |this, result, window, cx| {
                this.banners.force_stopping = false;
                cx.notify();
                if let Err(error) = result {
                    let notice = Notice::error(copy::FORCE_STOP_FAILED).detail(error.to_string());
                    this.report(notice, window, cx);
                }
            },
        );
    }

    pub(super) fn refresh_provider(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if self.banners.refreshing {
            return;
        }
        self.banners.refreshing = true;
        cx.notify();
        let payload = json!({ "instanceId": instance_id, "refreshModels": true });
        // The new status comes with the server's configuration, also when it did not change.
        crate::live::call(cx, "server.refreshProviders", payload, |this, _, cx| {
            this.banners.refreshing = false;
            cx.notify();
        });
    }

    /// The progress of the worktree the thread waits for.
    pub(super) fn setup(&self) -> Option<Value> {
        let snapshot = self.banners.setup.as_ref()?.latest()?;
        let (follow_up_sent, started) = (self.banners.follow_up_sent, self.banners.any_run_started);
        shows_setup(&snapshot, follow_up_sent, started).then_some(snapshot)
    }

    pub(super) fn cancel_setup(&mut self, cx: &mut Context<Self>) {
        let payload = json!({ "threadId": self.thread_id() });
        crate::live::call(cx, "worktreeSetup.cancel", payload, |_, _, cx| cx.notify());
    }

    /// Follows the setup of the thread's worktree, and the clock while something runs.
    pub fn follow_banners(&mut self, cx: &mut Context<Self>) {
        self.follow_checkout(cx);
        self.follow_away(cx);
        if self.banners.follows_setup && !self.banners.asked_setup && self.is_connected(cx) {
            self.banners.asked_setup = true;
            let input = json!({ "threadId": self.thread_id() });
            self.ask(
                cx,
                |data| async move { Ok(data.subscribe_worktree_setup(None, input).await?) },
                |this, result, _, cx| {
                    this.banners.asked_setup = result.is_ok();
                    this.banners.setup = result.ok();
                    this.follow_banners(cx);
                    cx.notify();
                },
            );
        }
        let setup = self.setup();
        let is_setting_up = self.banners.is_preparing
            || setup.is_some_and(|setup| text(&setup, "phase") == Some("running"));
        if self.banners.stop.is_none() && !is_setting_up {
            self.banners.tick = None;
        } else if self.banners.tick.is_none() {
            self.banners.tick = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
    }
}
