//! What a screen needs around a change: command ids, questions before it, notices after it and
//! the local clock.

use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use ortres_client::connection::RpcError;
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};

use super::{Live, call, call_in};
use crate::data::{DataError, PermissionStatus};
use crate::screens::snooze::iso_from_ms;

/// `ORCHESTRATION_V2_WS_METHODS.dispatchCommand`
pub const DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
        .unwrap_or_default()
}

/// A fresh id in the shape of `crypto.randomUUID()`, for commands and records this app creates.
pub fn new_id() -> String {
    let part = || {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_i64(now_ms());
        hasher.finish()
    };
    let bits = (u128::from(part()) << 64) | u128::from(part());
    let bits = bits & !(0xf000 << 64) & !(0xc000 << 48) | (0x4000 << 64) | (0x8000 << 48);
    let hex = format!("{bits:032x}");
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}

/// Sends one orchestration command; `command` has everything but its `commandId`.
pub fn dispatch<V: 'static>(
    cx: &mut Context<V>,
    command: Value,
    done: impl FnOnce(&mut V, Result<Value, DataError>, &mut Context<V>) + 'static,
) {
    dispatch_in(cx, None, command, done);
}

/// [`dispatch`] to the environment `environment_id`.
pub fn dispatch_in<V: 'static>(
    cx: &mut Context<V>,
    environment_id: Option<String>,
    mut command: Value,
    done: impl FnOnce(&mut V, Result<Value, DataError>, &mut Context<V>) + 'static,
) {
    command["commandId"] = new_id().into();
    call_in(cx, environment_id, DISPATCH_COMMAND, command, done);
}

/// Lets go of a thread's running agent, then goes on; a failure there does not hold `then` up
/// (`stopThreadSession`).
pub fn detach_sessions<V: 'static>(
    cx: &mut Context<V>,
    thread_id: String,
    then: impl FnOnce(&mut V, &mut Context<V>) + 'static,
) {
    detach_sessions_in(cx, None, thread_id, then);
}

/// [`detach_sessions`] on the environment `environment_id`.
pub fn detach_sessions_in<V: 'static>(
    cx: &mut Context<V>,
    environment_id: Option<String>,
    thread_id: String,
    then: impl FnOnce(&mut V, &mut Context<V>) + 'static,
) {
    let request = json!({ "threadId": thread_id });
    call_in(
        cx,
        environment_id.clone(),
        "orchestration.getThreadProjection",
        request,
        move |this, answer, cx| {
            let answer = answer.unwrap_or_default();
            let sessions = answer.get("providerSessions").and_then(Value::as_array);
            for session in sessions.into_iter().flatten() {
                let command = json!({
                    "type": "provider-session.detach",
                    "threadId": thread_id,
                    "providerSessionId": session.get("id"),
                    "reason": "client-requested",
                });
                dispatch_in(cx, environment_id.clone(), command, |_, _, _| {});
            }
            then(this, cx);
        },
    );
}

/// Whether this connection holds `scope`. A local connection does not say, and the server decides.
pub fn holds(cx: &App, scope: &str) -> bool {
    let environment = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.environment(None).ok());
    match environment.map(|environment| environment.permission_status()) {
        Some(PermissionStatus::Granted(held)) => held.iter().any(|held| held == scope),
        Some(PermissionStatus::Unknown) => true,
        None => false,
    }
}

/// The server's own text for a failure, or what this app knows about it.
pub fn reason(error: &DataError) -> String {
    match error {
        DataError::Rpc {
            error: RpcError::Fail(failure),
            ..
        } if failure["_tag"] == "GitCommandError" => {
            // Its message starts with the command and the folder, which a notice has no room for.
            let text = |key: &str| failure.get(key).and_then(Value::as_str);
            let detail = text("detail").unwrap_or_default();
            match text("reason") {
                Some(reason) => format!("{detail} ({reason})"),
                None => detail.to_owned(),
            }
        }
        DataError::Rpc { error, .. } => match error.message() {
            Some(message) => message.to_owned(),
            None => error.to_string(),
        },
        DataError::Authorization { reason, .. } => reason.clone(),
        other => other.to_string(),
    }
}

/// Shows a notice from an answer, where only the window's handle is at hand.
pub fn notify(window: AnyWindowHandle, note: Notification, cx: &mut App) {
    let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
}

pub fn notify_failure(
    window: AnyWindowHandle,
    title: impl Into<SharedString>,
    error: &DataError,
    cx: &mut App,
) {
    notify(window, Notification::error(reason(error)).title(title), cx);
}

/// A question asked before a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: SharedString,
    pub description: SharedString,
    pub confirm: SharedString,
    pub destructive: bool,
}

/// Asks, and runs `yes` once the user agrees. Escape and Cancel do nothing.
pub fn ask(
    window: &mut Window,
    cx: &mut App,
    question: Question,
    yes: impl Fn(&mut Window, &mut App) + 'static,
) {
    ask_either(window, cx, question, yes, |_, _| {});
}

/// [`ask`], with something to do for "no" as well.
pub fn ask_either(
    window: &mut Window,
    cx: &mut App,
    question: Question,
    yes: impl Fn(&mut Window, &mut App) + 'static,
    no: impl Fn(&mut Window, &mut App) + 'static,
) {
    let yes = std::rc::Rc::new(yes);
    let no = std::rc::Rc::new(no);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let (yes, no) = (yes.clone(), no.clone());
        dialog
            .title(question.title.clone())
            .description(question.description.clone())
            .ok_text(question.confirm.clone())
            .ok_variant(if question.destructive {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Primary
            })
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                yes(window, cx);
                true
            })
            .on_cancel(move |_, window, cx| {
                no(window, cx);
                true
            })
    });
}

/// The instant of a wall-clock time here, written as `2026-12-31T18:00:00.000`.
pub fn from_local(wall: &str) -> Option<i64> {
    date_parse(wall)
}

/// Minutes to add to UTC for the local wall clock at `ms`.
pub fn offset_minutes(ms: i64) -> i64 {
    let offset_of_wall = |wall: i64| {
        let text = iso_from_ms(wall);
        from_local(text.trim_end_matches('Z')).map_or(0, |instant| wall - instant)
    };
    // The first step reads the clock at a slightly wrong wall time, the second at the right one.
    // Whole seconds only, as the text has no more.
    let ms = ms.div_euclid(1000) * 1000;
    offset_of_wall(ms + offset_of_wall(ms)) / 60_000
}

/// Whether times are written as `6:00 PM`; the system's own choice is not readable here, so
/// "locale" follows the web app's English.
pub fn twelve_hour(preferences: &Value) -> bool {
    preferences.get("timestampFormat").and_then(Value::as_str) != Some("24-hour")
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn ids_are_version_four_and_differ() {
        let (one, two) = (new_id(), new_id());
        assert_ne!(one, two);
        assert_eq!(one.len(), 36);
        assert_eq!(&one[14..15], "4");
        assert!(matches!(&one[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn the_offset_turns_an_instant_into_the_local_wall_clock() {
        for ms in [1_797_940_800_000, 1_782_000_000_000] {
            let wall = iso_from_ms(ms + offset_minutes(ms) * 60_000);
            assert_eq!(from_local(wall.trim_end_matches('Z')), Some(ms));
        }
    }
}
