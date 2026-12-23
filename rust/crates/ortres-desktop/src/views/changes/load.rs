//! Fetches a diff and reads it off the interface thread (`useCheckpointDiff` in
//! `apps/web/src/state/queries.ts`).

use std::sync::{Arc, Mutex, PoisonError};

use eframe::egui::Context;
use ortres_client::connection::Session;
use serde_json::{Value, json};
use tokio::task::AbortHandle;

use super::Selection;
use super::patch::{Document, Section};
use super::turns::Turn;
use crate::server::Server;

const GET_TURN_DIFF: &str = "orchestration.getTurnDiff";
const GET_FULL_THREAD_DIFF: &str = "orchestration.getFullThreadDiff";

/// One diff the server can be asked for. The same target gives the same diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub selection: Selection,
    from: u64,
    to: u64,
    pub ignore_whitespace: bool,
    revision: String,
}

impl Target {
    /// `None` when no turn has finished. A turn that is gone gives the latest one.
    pub fn of(selection: &Selection, turns: &[Turn], ignore_whitespace: bool) -> Option<Self> {
        let latest = turns.first()?;
        let (selection, from, turn) = match selection {
            Selection::Thread => (Selection::Thread, 0, latest),
            Selection::Turn(run) => {
                let turn = turns.iter().find(|turn| turn.run == *run).unwrap_or(latest);
                let selection = Selection::Turn(turn.run.clone());
                (selection, turn.count.saturating_sub(1), turn)
            }
        };
        Some(Self {
            selection,
            from,
            to: turn.count,
            ignore_whitespace,
            revision: turn.revision.clone(),
        })
    }

    /// The web app asks for the first turn as the whole thread up to it, which is the same.
    fn request(&self, thread_id: &str) -> (&'static str, Value) {
        let mut payload = json!({
            "threadId": thread_id,
            "toTurnCount": self.to,
            "ignoreWhitespace": self.ignore_whitespace,
        });
        if self.from == 0 {
            return (GET_FULL_THREAD_DIFF, payload);
        }
        payload["fromTurnCount"] = self.from.into();
        (GET_TURN_DIFF, payload)
    }
}

/// `turnDiffSections`: the thread folder's patch, then each tracked repository's.
fn sections(reply: Value) -> Option<Vec<Section>> {
    fn text(value: &mut Value, key: &str) -> Option<String> {
        match value.get_mut(key)?.take() {
            Value::String(text) => Some(text),
            _ => None,
        }
    }
    let mut reply = reply;
    let mut sections = vec![Section {
        folder: String::new(),
        patch: text(&mut reply, "diff")?,
    }];
    if let Some(Value::Array(repositories)) = reply.get_mut("repositories") {
        for repository in repositories {
            sections.push(Section {
                folder: text(repository, "relativePath")?,
                patch: text(repository, "diff")?,
            });
        }
    }
    Some(sections)
}

type Answer = Result<Document, String>;

/// A diff on its way. Dropping it cancels the request.
pub struct Load {
    pub target: Target,
    pub session: Arc<Session>,
    answer: Arc<Mutex<Option<Answer>>>,
    task: AbortHandle,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Load {
    pub fn start(
        server: &Server,
        session: Arc<Session>,
        ctx: &Context,
        thread_id: &str,
        target: Target,
    ) -> Self {
        let answer = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&answer);
        let ctx = ctx.clone();
        let rpc = session.rpc().clone();
        let (method, payload) = target.request(thread_id);
        let task = server.runtime().spawn(async move {
            let read = match rpc.call(method, payload).await {
                Ok(reply) => {
                    tokio::task::spawn_blocking(move || sections(reply).map(Document::read))
                        .await
                        .ok()
                        .flatten()
                        .ok_or_else(|| "The server sent an unknown answer.".to_owned())
                }
                Err(error) => Err(error.to_string()),
            };
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(read);
            ctx.request_repaint();
        });
        Self {
            target,
            session,
            answer,
            task: task.abort_handle(),
        }
    }

    pub fn take(&self) -> Option<Answer> {
        self.answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::patch::tests::edit;
    use super::super::turns::tests::{checkpoint, rows};
    use super::super::turns::turns;
    use super::*;

    #[test]
    fn asks_for_a_turn_or_the_whole_thread() {
        let turns = turns(
            &rows(vec![
                checkpoint("a", 1),
                checkpoint("b", 2),
                checkpoint("c", 3),
            ]),
            &rows(Vec::new()),
        );
        let ask = |selection: Selection| {
            let target = Target::of(&selection, &turns, true).unwrap();
            (target.request("t"), target.selection)
        };
        let whole = |to: u64| {
            let payload = json!({"threadId": "t", "toTurnCount": to, "ignoreWhitespace": true});
            (GET_FULL_THREAD_DIFF, payload)
        };
        assert_eq!(ask(Selection::Thread), (whole(3), Selection::Thread));
        let turn = |run: &str| Selection::Turn(run.to_owned());
        assert_eq!(ask(turn("a")), (whole(1), turn("a")));
        let last = json!({"threadId": "t", "fromTurnCount": 2, "toTurnCount": 3,
            "ignoreWhitespace": true});
        assert_eq!(ask(turn("c")), ((GET_TURN_DIFF, last.clone()), turn("c")));
        assert_eq!(ask(turn("gone")), ((GET_TURN_DIFF, last), turn("c")));
        assert_eq!(Target::of(&Selection::Thread, &[], true), None);
    }

    #[test]
    fn reads_the_patches_of_every_repository() {
        let reply = json!({"threadId": "t", "fromTurnCount": 0, "toTurnCount": 1,
            "diff": edit("a.rs", "x"),
            "repositories": [{"name": "Api", "repositoryPath": "/api", "relativePath": "../api",
                "diff": edit("b.rs", "x")}]});
        let document = Document::read(sections(reply).unwrap());
        let mut paths: Vec<_> = document.files.iter().map(|file| &*file.path).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["../api/b.rs", "a.rs"]);
        assert_eq!(sections(json!({"diff": 1})), None);
        assert_eq!(sections(json!(null)), None);
    }
}
