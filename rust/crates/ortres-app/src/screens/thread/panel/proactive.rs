//! The panel that opens by itself (`useProactivePanels.ts`): a pull request that was just linked
//! to the thread, or the changes of a turn that just completed. What the user opened or closed
//! since the turn began wins.

use std::collections::HashMap;

use gpui_kit::*;
use ortres_client::store::{Row, ThreadProjection};
use ortres_client::thread_workflows::{active_run, activity_run, run_status};
use serde_json::Value;

use super::PanelView;
use super::details::pull_requests::request_tab;
use super::tabs::same_tab;
use crate::live::Live;
use crate::screens::thread::page::PanelTab;

/// What was offered for each thread, so that a page made again does not offer it twice. As
/// with the web's `observedThreadPullRequests`, the next start of the app may offer it again.
#[derive(Default)]
struct Offers(HashMap<String, Offered>);

impl Global for Offers {}

#[derive(Clone, Debug, Default, PartialEq)]
struct Offered {
    requests: Option<String>,
    run: Option<String>,
}

/// The parts of the thread that can make something new to open.
#[derive(Debug)]
struct Last {
    enabled: bool,
    running: Option<String>,
    completed: Option<String>,
    checkpoint: Option<Row>,
    links: [Option<Value>; 2],
}

const LINKS: [&str; 2] = ["pullRequests", "linkedPullRequest"];

/// What the last look at the thread saw.
#[derive(Debug, Default)]
pub(super) struct Observed {
    /// The run under way; `None` before the first look.
    running: Option<Option<String>>,
    /// The latest run seen under way.
    turn: Option<String>,
    /// How often the user had changed the panel when that run began.
    changes: u64,
    last: Option<Last>,
}

/// The thread as it is now.
struct Seen<'a> {
    /// `proactivePanelsEnabled`; the thread is followed without it too.
    enabled: bool,
    running: Option<&'a str>,
    /// The run that finished, once none is under way.
    completed: Option<&'a str>,
    /// The checkpoint of the completed run.
    checkpoint: Option<&'a Row>,
    /// The pull requests linked to the thread, as one word.
    requests: Option<String>,
    /// How often the user has changed the panel.
    changes: u64,
    /// What was offered before, for this thread.
    offered: &'a Offered,
}

/// What to open, and what to remember of it.
#[derive(Debug, Default, PartialEq)]
struct Offer {
    requests: bool,
    changes_of: Option<String>,
    offered: Offered,
}

/// `resolveProactiveTurnDiffAction`: `None` while the turn's changes are not known yet.
fn worth_showing(checkpoint: Option<&Row>) -> Option<bool> {
    let checkpoint = checkpoint?;
    let status = checkpoint.str("status").unwrap_or_default();
    if status == "missing" {
        return None;
    }
    let number = |value: &Value, key: &str| value[key].as_u64().unwrap_or(0);
    let (count, lines) = match checkpoint.get("filesTotal").filter(|it| it.is_object()) {
        Some(all) => (
            number(all, "count"),
            number(all, "additions") + number(all, "deletions"),
        ),
        None => {
            let files = checkpoint.get("files").and_then(Value::as_array);
            files
                .into_iter()
                .flatten()
                .fold((0, 0), |(count, lines), file| {
                    (
                        count + 1,
                        lines + number(file, "additions") + number(file, "deletions"),
                    )
                })
        }
    };
    Some(status == "ready" && (count >= 3 || lines >= 50))
}

impl Observed {
    fn look(&mut self, seen: &Seen<'_>) -> Offer {
        let new_turn = seen.running.is_some() && seen.running != self.turn.as_deref();
        if self.running.is_none() || new_turn {
            self.changes = seen.changes;
        }
        if let Some(running) = seen.running {
            self.turn = Some(running.to_owned());
        }
        let untouched = self.changes == seen.changes;
        let mut offered = seen.offered.clone();
        let mut offer = Offer::default();
        if seen.requests.is_some() && offered.requests != seen.requests {
            offered.requests.clone_from(&seen.requests);
            offer.requests = seen.enabled && untouched;
        }
        let previous = self.running.replace(seen.running.map(str::to_owned));
        // A linked pull request is what there is to look at; its changes are on that page.
        let completed = seen.completed.filter(|run| {
            let was_running = previous
                .as_ref()
                .is_none_or(|it| it.as_deref() == Some(*run));
            let is_new = offered.run.as_deref() != Some(*run);
            seen.enabled && seen.requests.is_none() && was_running && is_new
        });
        if let Some(run) = completed {
            match worth_showing(seen.checkpoint) {
                // Asked again once the checkpoint is here.
                None => self.running = previous,
                Some(true) if untouched => {
                    offered.run = Some(run.to_owned());
                    offer.changes_of = Some(run.to_owned());
                }
                Some(_) => offered.run = Some(run.to_owned()),
            }
        }
        offer.offered = offered;
        offer
    }
}

fn requests_of(thread: &Row) -> Vec<Value> {
    let linked = thread.get("pullRequests").and_then(Value::as_array);
    match linked.filter(|links| !links.is_empty()) {
        Some(links) => links.clone(),
        None => (thread.get("linkedPullRequest").filter(|it| it.is_object()))
            .cloned()
            .into_iter()
            .collect(),
    }
}

fn word(links: &[Value]) -> Option<String> {
    let mut words: Vec<String> = links
        .iter()
        .map(|link| format!("{}#{}", link["repository"], link["number"]))
        .collect();
    words.sort();
    (!words.is_empty()).then(|| words.join(" "))
}

fn completed_run(projection: &ThreadProjection) -> Option<&str> {
    if active_run(projection).is_some() {
        return None;
    }
    let run = activity_run(projection)?;
    (run_status(run) == "completed").then(|| run.id())
}

impl Last {
    /// Compares without building anything: this runs with each piece of streamed text.
    fn is(
        &self,
        enabled: bool,
        running: Option<&str>,
        completed: Option<&str>,
        checkpoint: Option<&Row>,
        thread: &Row,
    ) -> bool {
        self.enabled == enabled
            && self.running.as_deref() == running
            && self.completed.as_deref() == completed
            && self.checkpoint.as_ref() == checkpoint
            && LINKS
                .iter()
                .zip(&self.links)
                .all(|(key, held)| thread.get(key) == held.as_ref())
    }
}

impl PanelView {
    /// Opens what is new in the thread, while `proactivePanelsEnabled` is on.
    pub(super) fn look_for_news(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let enabled = Live::get(cx)
            .is_some_and(|live| live.preferences().values()["proactivePanelsEnabled"] == true);
        let context = self.context.read(cx);
        let Some(thread_id) = context.thread_id() else {
            return;
        };
        // The thread is not loaded yet.
        let Some(state) = context.timeline().map(|timeline| timeline.state()) else {
            return;
        };
        let Some(projection) = &state.projection else {
            return;
        };
        let thread = &projection.thread;
        let running = active_run(projection).map(Row::id);
        let completed = completed_run(projection);
        let checkpoint = completed.and_then(|run| {
            projection.checkpoints.iter().find(|row| {
                row.str("runId") == Some(run) && row.get("appRunOrdinal") != Some(&Value::Null)
            })
        });
        let last = self.observed.last.as_ref();
        if last.is_some_and(|last| last.is(enabled, running, completed, checkpoint, thread)) {
            return;
        }
        let thread_id = thread_id.to_owned();
        let environment = context.environment_id().map(str::to_owned);
        let links = requests_of(thread);
        let project = thread.str("projectId").map(str::to_owned);
        let held = cx
            .try_global::<Offers>()
            .and_then(|offers| offers.0.get(&thread_id))
            .cloned()
            .unwrap_or_default();
        let offer = self.observed.look(&Seen {
            enabled,
            running,
            completed,
            checkpoint,
            requests: word(&links),
            changes: self.user_changes,
            offered: &held,
        });
        self.observed.last = Some(Last {
            enabled,
            running: running.map(str::to_owned),
            completed: completed.map(str::to_owned),
            checkpoint: checkpoint.cloned(),
            links: LINKS.map(|key| thread.get(key).cloned()),
        });
        if offer.offered != held {
            let offers = cx.default_global::<Offers>();
            offers.0.insert(thread_id, offer.offered.clone());
        }
        let shown = self.tabs.current().filter(|_| self.tabs.open);
        let tab = if offer.requests {
            let tab = match (&links[..], project, environment) {
                ([link], Some(project), Some(environment)) => {
                    request_tab(&project, &environment, link)
                }
                _ => Some(PanelTab::Related),
            };
            // A tab that is there already stays where the user left it.
            tab.filter(|tab| !self.tabs.tabs.iter().any(|held| same_tab(held, tab)))
        } else if offer.changes_of.is_some() && !matches!(shown, Some(PanelTab::PullRequest { .. }))
        {
            Some(PanelTab::Changes)
        } else {
            None
        };
        if let Some(tab) = tab {
            let changes = self.user_changes;
            self.show(tab, window, cx);
            // The app opened it, not the user.
            self.user_changes = changes;
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    fn checkpoint(run: &str, files: u64) -> Row {
        let files: Vec<Value> = (0..files).map(|_| json!({ "additions": 1 })).collect();
        Row::from(json!({ "runId": run, "status": "ready", "files": files }))
    }

    fn look(
        observed: &mut Observed,
        running: Option<&str>,
        checkpoints: &[Row],
        changes: u64,
        offered: &mut Offered,
    ) -> Option<String> {
        let offer = observed.look(&Seen {
            enabled: true,
            running,
            completed: running.is_none().then_some("one"),
            checkpoint: checkpoints.first(),
            requests: None,
            changes,
            offered,
        });
        *offered = offer.offered.clone();
        offer.changes_of
    }

    #[test]
    fn a_completed_turn_opens_its_changes_once_and_only_over_no_choice_of_the_user() {
        let large = [checkpoint("one", 3)];
        let (mut observed, mut offered) = (Observed::default(), Offered::default());
        assert_eq!(look(&mut observed, Some("one"), &[], 0, &mut offered), None);
        // The turn has ended and its checkpoint is still on the way.
        assert_eq!(look(&mut observed, None, &[], 0, &mut offered), None);
        assert_eq!(
            look(&mut observed, None, &large, 0, &mut offered).as_deref(),
            Some("one")
        );
        // The page is made again.
        let mut again = Observed::default();
        assert_eq!(look(&mut again, None, &large, 0, &mut offered), None);

        let (mut closed, mut offered) = (Observed::default(), Offered::default());
        look(&mut closed, Some("one"), &[], 0, &mut offered);
        assert_eq!(look(&mut closed, None, &large, 1, &mut offered), None);

        let (mut small, mut offered) = (Observed::default(), Offered::default());
        let one_file = [checkpoint("one", 1)];
        assert_eq!(look(&mut small, None, &one_file, 0, &mut offered), None);
    }
}
