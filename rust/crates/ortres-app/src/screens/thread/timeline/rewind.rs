//! "Edit from here": which messages the thread can be rewound to before, asking for it, and
//! giving the message back to the composer once the server has done it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use ortres_client::store::{Row, RowVisibility, ThreadState};
use ortres_client::thread_commands::uuid_v4;
use serde_json::{Value, json};

use super::files::MOST_BYTES;
use super::images::attachment_bytes;
use super::strings;
use super::view::{DISPATCH, TimelineView};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

const WAIT: Duration = Duration::from_secs(120);
const SETTLED: [&str; 5] = [
    "completed",
    "interrupted",
    "failed",
    "cancelled",
    "rolled_back",
];

/// The messages that can be edited, and the number of turns each rewinds to.
#[derive(Default)]
pub struct Targets {
    by_message: HashMap<String, u64>,
    /// What they were read from.
    read: Option<(Vec<usize>, bool)>,
}

impl Targets {
    pub fn get(&self, message: &str) -> Option<u64> {
        self.by_message.get(message).copied()
    }

    /// Reads them again when something they depend on changed. Returns whether they did.
    pub fn follow(&mut self, state: &ThreadState) -> bool {
        let Some(shown) = &state.projection else {
            return false;
        };
        let read = (
            vec![
                Arc::as_ptr(&shown.runs) as usize,
                Arc::as_ptr(&shown.attempts) as usize,
                Arc::as_ptr(&shown.provider_turns) as usize,
                Arc::as_ptr(&shown.provider_threads) as usize,
                Arc::as_ptr(&shown.checkpoints) as usize,
                shown.visible_turn_items.len(),
            ],
            state.history.has_more,
        );
        if self.read.as_ref() == Some(&read) {
            return false;
        }
        self.read = Some(read);
        let next = targets(state);
        let changed = next != self.by_message;
        self.by_message = next;
        changed
    }
}

fn number(row: &Row, key: &str) -> Option<u64> {
    row.get(key).and_then(Value::as_u64)
}

/// Scopes whose checkpoints belong to a repository of a task folder, never to the thread.
fn repository_scopes(state: &ThreadState) -> HashSet<&str> {
    let scopes = state
        .projection
        .iter()
        .flat_map(|shown| shown.checkpoint_scopes.iter());
    scopes
        .filter(|scope| scope.str("repositoryPath").is_some())
        .map(Row::id)
        .collect()
}

/// `repositoryRewindCheckpoint`: the snapshot a repository goes back to, if it has a true one.
fn repository_checkpoint<'a>(own: &[&'a Row], target: u64) -> Option<&'a Row> {
    let at = |checkpoint: &Row| number(checkpoint, "ordinalWithinScope").unwrap_or_default();
    let ready = own
        .iter()
        .filter(|held| held.str("status") == Some("ready"));
    let first = ready
        .filter(|held| at(held) >= target)
        .min_by_key(|held| at(held))?;
    let of_run = |held: &Row| held.str("runId").is_some();
    // A later run's own snapshot holds that run's changes, not the state before them.
    if at(first) != target && of_run(first) {
        return None;
    }
    let end = at(first);
    // A run whose snapshot failed in between may have changed the repository unrecorded.
    let is_unrecorded = own.iter().any(|held| {
        of_run(held)
            && matches!(held.str("status"), Some("error" | "missing"))
            && at(held) > target
            && at(held) < end
    });
    (!is_unrecorded).then_some(*first)
}

/// Whether a task folder's repositories can go back although the folder itself cannot
/// (`rewindFileRestore`).
pub fn can_restore_repositories(state: &ThreadState, target: &Row) -> bool {
    let Some(shown) = &state.projection else {
        return false;
    };
    let ordinal = number(target, "appRunOrdinal").unwrap_or_default();
    repository_scopes(state).into_iter().any(|scope| {
        let own: Vec<&Row> = shown
            .checkpoints
            .iter()
            .filter(|held| held.str("scopeId") == Some(scope))
            .collect();
        repository_checkpoint(&own, ordinal).is_some()
    })
}

/// What "Revert files too" can do in the dialog that is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restore {
    Nothing,
    Files,
    /// Only the repositories of a task folder.
    Repositories,
}

/// `findRevertCheckpoint`
pub fn checkpoint(state: &ThreadState, turns: u64) -> Option<&Row> {
    let repositories = repository_scopes(state);
    let checkpoints = &state.projection.as_ref()?.checkpoints;
    checkpoints.iter().rev().find(|checkpoint| {
        let run = number(checkpoint, "appRunOrdinal");
        !repositories.contains(checkpoint.str("scopeId").unwrap_or_default())
            && checkpoint.str("status") != Some("stale")
            && if turns == 0 {
                number(checkpoint, "ordinalWithinScope") == Some(0) && run.is_none()
            } else {
                run == Some(turns)
            }
    })
}

/// `deriveAvailableRevertTurnCounts`: where the provider's conversation can go back to.
fn available(state: &ThreadState) -> HashSet<u64> {
    let mut available = HashSet::new();
    let Some(shown) = &state.projection else {
        return available;
    };
    let active = shown.thread.str("activeProviderThreadId");
    let provider = shown
        .provider_threads
        .iter()
        .find(|provider| Some(provider.id()) == active);
    let instance = shown
        .thread
        .get("modelSelection")
        .map(|model| &model["instanceId"]);
    let Some(provider) = provider.filter(|provider| {
        provider.str("providerSessionId").is_some()
            && provider.get("providerInstanceId") == instance
    }) else {
        return available;
    };
    available.insert(0);
    for run in shown.runs.iter() {
        let Some(attempt) = run.str("activeAttemptId") else {
            continue;
        };
        let turns = shown.provider_turns.iter();
        let latest = turns
            .filter(|turn| turn.str("runAttemptId") == Some(attempt))
            .max_by_key(|turn| number(turn, "ordinal"));
        let turn = latest.or_else(|| {
            let attempt = shown.attempts.iter().find(|held| held.id() == attempt)?;
            let id = attempt.str("providerTurnId")?;
            shown.provider_turns.iter().find(|turn| turn.id() == id)
        });
        if turn.and_then(|turn| turn.str("providerThreadId")) == Some(provider.id()) {
            available.extend(number(run, "ordinal"));
        }
    }
    available
}

/// `deriveRevertTurnCountByUserMessageId`
fn targets(state: &ThreadState) -> HashMap<String, u64> {
    let mut by_message = HashMap::new();
    let Some(shown) = &state.projection else {
        return by_message;
    };
    let turns: HashMap<&str, u64> = shown
        .checkpoints
        .iter()
        .filter(|checkpoint| checkpoint.str("status") != Some("stale"))
        .filter_map(|checkpoint| {
            Some((
                checkpoint.str("runId")?,
                number(checkpoint, "appRunOrdinal")?,
            ))
        })
        .collect();
    let settled: HashSet<&str> = shown
        .runs
        .iter()
        .filter(|run| SETTLED.contains(&run.str("status").unwrap_or_default()))
        .map(Row::id)
        .collect();
    let available = available(state);
    // A paged history cannot tell that the first loaded run started the thread.
    let from_start = !state.history.has_more && checkpoint(state, 0).is_some();
    let mut of_run: HashMap<&str, Option<u64>> = HashMap::new();
    let mut previous: Option<&str> = None;
    for row in shown.visible_turn_items.iter() {
        let kind = row.item.str("type");
        let is_message = matches!(kind, Some("user_message" | "assistant_message"));
        // Inherited history belongs to the source thread.
        if row.visibility == RowVisibility::Inherited
            || !(is_message || kind == Some("notification"))
        {
            continue;
        }
        let Some(run) = row.item.str("runId") else {
            continue;
        };
        let target = *of_run.entry(run).or_insert_with(|| {
            let target = match previous {
                None => from_start.then_some(0),
                Some(previous) => turns.get(previous).copied(),
            };
            previous = Some(run);
            target
        });
        let is_turn = matches!(
            row.item.str("inputIntent"),
            Some("turn_start" | "queued_turn")
        );
        if kind != Some("user_message") || !is_turn || !settled.contains(run) {
            continue;
        }
        if let (Some(target), Some(message)) = (target, row.item.str("messageId"))
            && available.contains(&target)
        {
            by_message.insert(message.to_owned(), target);
        }
    }
    by_message
}

/// A rewind the server was asked for.
pub struct Rewinding {
    command: String,
    message: Row,
    files: Vec<(Value, Vec<u8>)>,
    /// What the server must show before the rewind counts as done.
    turns: u64,
    provider: Option<Row>,
    known_providers: HashSet<String>,
    witness: String,
    accepted: bool,
    _timeout: Task<()>,
}

/// `inspect` of `waitForRevertedMessage`: `None` while the server is still at it.
fn outcome(state: &ThreadState, rewinding: &Rewinding) -> Option<Result<(), String>> {
    let shown = state.projection.as_ref()?;
    if let Some(failure) = shown.thread.get("rollbackFailure")
        && failure["requestId"] == *rewinding.command
    {
        return Some(Err(failure["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned()));
    }
    let turns = rewinding.turns;
    let is_reset = |provider: &Row| {
        let held = rewinding.provider.as_ref();
        let is_same = held.is_some_and(|held| held.id() == provider.id());
        // Claude starts a fresh root session when rewound to the start.
        let is_fresh = turns == 0
            && provider.get("ownerNodeId").is_none_or(Value::is_null)
            && provider.str("appThreadId") == Some(shown.thread.id())
            && provider.get("providerInstanceId")
                == held.and_then(|held| held.get("providerInstanceId"))
            && !rewinding.known_providers.contains(provider.id());
        (is_same || is_fresh) && number(provider, "lastRunOrdinal") == (turns > 0).then_some(turns)
    };
    let is_rolled_back = shown
        .runs
        .iter()
        .any(|run| run.id() == rewinding.witness && run.str("status") == Some("rolled_back"));
    (rewinding.accepted && is_rolled_back && shown.provider_threads.iter().any(is_reset))
        .then_some(Ok(()))
}

/// The repositories that kept their changes (`thread.rollbackUnrestored`).
fn unrestored(state: &ThreadState, command: &str) -> Option<String> {
    let held = state
        .projection
        .as_ref()?
        .thread
        .get("rollbackUnrestored")?;
    if held["requestId"] != *command {
        return None;
    }
    let names: Vec<&str> = held["repositories"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    (!names.is_empty()).then(|| strings::unrestored(&names))
}

impl TimelineView {
    /// Whether "Edit from here" can be pressed now; `None` where it is not offered at all.
    pub(super) fn rewind_target(&self, message: &Row, cx: &App) -> Option<(u64, bool)> {
        let turns = self.targets.get(message.str("messageId")?)?;
        let composer = self.composer.as_ref()?.read(cx);
        let data = Live::get(cx).and_then(Live::data);
        let environment = data.and_then(|data| data.environment(None).ok())?;
        environment
            .check_permission(DISPATCH, &json!({"type": "checkpoint.rollback"}))
            .ok()?;
        let thread = &self.shown.projection.as_ref()?.thread;
        let instance = thread.get("modelSelection")?["instanceId"].as_str()?;
        let config = composer.config(cx);
        let provider = config
            .as_deref()
            .and_then(|config| ortres_client::provider_skills::find_provider(config, instance));
        if provider.is_some_and(|provider| provider["supportsConversationRollback"] == false) {
            return None;
        }
        Some((turns, !self.rows.is_working() && self.rewinding.is_none()))
    }

    pub(super) fn ask_rewind(
        &mut self,
        message: Row,
        turns: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread = self.shown.projection.as_ref().map(|shown| &shown.thread);
        // The server refuses to restore files outside a worktree.
        let folder = thread.and_then(|thread| thread.str("worktreePath"));
        let target = checkpoint(&self.shown, turns);
        let status = target.and_then(|target| target.str("status"));
        self.restore = match (folder, status) {
            (Some(_), Some("ready")) => Restore::Files,
            _ => Restore::Nothing,
        };
        // Only a missing snapshot depends on the task folder.
        if let (Some(folder), Some("missing"), Some(target)) = (folder, status, target) {
            let restorable = can_restore_repositories(&self.shown, target);
            let payload = json!({ "worktreePath": folder });
            live::call(
                cx,
                "filesystem.taskFolder",
                payload,
                move |this, reply, cx| {
                    let is_folder_only = reply.is_ok_and(|reply| {
                        reply["taskFolder"]["projectIsWorktree"] == Value::Bool(false)
                    });
                    if is_folder_only && restorable {
                        this.restore = Restore::Repositories;
                        cx.notify();
                        cx.refresh_windows();
                    }
                },
            );
        }
        let view = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = Theme::installed(cx);
            let restore = view.read(cx).restore;
            let (description, revert) = if restore == Restore::Repositories {
                (strings::REWIND_REPOSITORIES, strings::REVERT_REPOSITORIES)
            } else {
                (strings::REWIND_DESCRIPTION, strings::REVERT_FILES)
            };
            let go = |restore_files: bool| {
                let (view, message) = (view.clone(), message.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    view.update(cx, |this, cx| {
                        this.rewind(message.clone(), turns, restore_files, cx);
                    });
                }
            };
            dialog
                .title(strings::REWIND_TITLE)
                .w(px(560.))
                .child(
                    v_flex()
                        .text_color(theme.colors.muted_foreground)
                        .child(description),
                )
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .flex_wrap()
                        .justify_end()
                        .child(
                            Button::new("rewind-cancel")
                                .label(strings::CANCEL)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rewind-files")
                                .label(revert)
                                .variant(ButtonVariant::DestructiveOutline)
                                .size(ButtonSize::Sm)
                                .disabled(restore == Restore::Nothing)
                                .on_click(go(true)),
                        )
                        .child(
                            Button::new("rewind-keep")
                                .label(strings::REVERT_KEEP)
                                .size(ButtonSize::Sm)
                                .on_click(go(false)),
                        ),
                )
        });
    }

    /// Reads the message's files first: the rewind removes them from the server.
    fn rewind(&mut self, message: Row, turns: u64, restore_files: bool, cx: &mut Context<Self>) {
        let attached: Vec<Value> = message
            .get("attachments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let room = self
            .composer
            .as_ref()
            .map(|composer| composer.read(cx).room_for(attached.len()));
        if let Some(Err(problem)) = room {
            self.problem = Some(problem.to_owned());
            cx.notify();
            return;
        }
        self.problem = None;
        live::run(
            cx,
            move |data| async move {
                let mut files = Vec::with_capacity(attached.len());
                for file in attached {
                    let id = file["id"].as_str().unwrap_or_default();
                    let Ok(bytes) = attachment_bytes(&data, id, MOST_BYTES).await else {
                        return Ok(None);
                    };
                    files.push((file, bytes));
                }
                Ok(Some(files))
            },
            move |this, files, cx| match files {
                Ok(Some(files)) => {
                    this.send_rewind(message, turns, restore_files, files, cx);
                }
                _ => {
                    this.problem = Some(strings::ATTACHMENT_UNRESTORABLE.to_owned());
                    cx.notify();
                }
            },
        );
    }

    fn send_rewind(
        &mut self,
        message: Row,
        turns: u64,
        restore_files: bool,
        files: Vec<(Value, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = &self.shown.projection else {
            return;
        };
        let target = checkpoint(&self.shown, turns);
        let witness = shown
            .runs
            .iter()
            .filter(|run| {
                number(run, "ordinal").is_some_and(|ordinal| ordinal > turns)
                    && run.str("status") != Some("rolled_back")
                    && SETTLED.contains(&run.str("status").unwrap_or_default())
            })
            .max_by_key(|run| number(run, "ordinal"));
        let (Some(target), Some(witness), Ok(command)) = (target, witness, uuid_v4()) else {
            self.problem = Some(strings::THREAD_CHANGED.to_owned());
            cx.notify();
            return;
        };
        let payload = json!({
            "type": "checkpoint.rollback",
            "restoreFiles": restore_files,
            "commandId": command,
            "threadId": shown.thread.id(),
            "scopeId": target.get("scopeId"),
            "checkpointId": target.id(),
        });
        let active = shown.thread.str("activeProviderThreadId");
        let providers = shown.provider_threads.iter();
        let timeout = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WAIT).await;
            let _ = this.update(cx, |this, cx| {
                this.rewinding = None;
                this.problem = Some(strings::REWIND_TIMED_OUT.to_owned());
                cx.notify();
            });
        });
        self.rewinding = Some(Rewinding {
            command: command.clone(),
            message,
            files,
            turns,
            provider: providers
                .clone()
                .find(|provider| Some(provider.id()) == active)
                .cloned(),
            known_providers: providers.map(|provider| provider.id().to_owned()).collect(),
            witness: witness.id().to_owned(),
            accepted: false,
            _timeout: timeout,
        });
        cx.notify();
        live::call(cx, DISPATCH, payload, move |this, result, cx| {
            let Some(rewinding) = &mut this.rewinding else {
                return;
            };
            if rewinding.command != command {
                return;
            }
            match result {
                Ok(_) => {
                    rewinding.accepted = true;
                    this.follow_rewind(cx);
                }
                Err(error) => {
                    this.rewinding = None;
                    this.problem = Some(error.to_string());
                    cx.notify();
                }
            }
        });
    }

    /// Ends a rewind that the thread now shows as done or refused.
    pub(super) fn follow_rewind(&mut self, cx: &mut Context<Self>) {
        let Some(outcome) = self
            .rewinding
            .as_ref()
            .and_then(|rewinding| outcome(&self.shown, rewinding))
        else {
            return;
        };
        let Some(rewinding) = self.rewinding.take() else {
            return;
        };
        match outcome {
            Ok(()) => {
                self.problem = unrestored(&self.shown, &rewinding.command);
                if let Some(composer) = &self.composer {
                    composer.update(cx, |composer, cx| {
                        composer.in_window(cx, move |composer, window, cx| {
                            let Rewinding { message, files, .. } = rewinding;
                            composer.restore_rewound(&message, files, window, cx);
                        });
                    });
                }
            }
            Err(problem) => self.problem = Some(problem),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::super::recorded;
    use super::*;

    fn state() -> ThreadState {
        let run = |n: u64| {
            json!({"id": format!("r{n}"), "ordinal": n, "status": "completed",
                "activeAttemptId": format!("a{n}")})
        };
        let turn = |n: u64| {
            json!({"id": format!("t{n}"), "ordinal": 1, "runAttemptId": format!("a{n}"),
                "providerThreadId": "p"})
        };
        let checkpoint = |id: &str, run: Option<u64>, within: u64| {
            json!({"id": id, "scopeId": "s", "status": "ready", "appRunOrdinal": run,
                "runId": run.map(|run| format!("r{run}")), "ordinalWithinScope": within})
        };
        let message = |n: u64| {
            json!({"id": format!("i{n}"), "type": "user_message",
                "runId": format!("r{n}"), "messageId": format!("m{n}"),
                "inputIntent": "turn_start"})
        };
        let thread = json!({"id": "thread-1", "activeProviderThreadId": "p",
            "modelSelection": {"instanceId": "codex"}});
        recorded::state(&json!({
            "thread": thread,
            "runs": [run(1), run(2)],
            "attempts": [],
            "providerTurns": [turn(1), turn(2)],
            "providerThreads": [{"id": "p", "providerSessionId": "s",
                "providerInstanceId": "codex"}],
            "checkpoints": [checkpoint("c0", None, 0), checkpoint("c1", Some(1), 1)],
            "items": [message(1), message(2)],
        }))
    }

    #[test]
    fn each_message_rewinds_to_the_turns_before_it() {
        let state = state();
        let targets = targets(&state);
        assert_eq!((targets.get("m1"), targets.get("m2")), (Some(&0), Some(&1)));
        assert_eq!(checkpoint(&state, 0).map(Row::id), Some("c0"));
        assert_eq!(checkpoint(&state, 1).map(Row::id), Some("c1"));
    }
}
