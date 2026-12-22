//! Reads older settled threads, which the shell leaves out: pages for a project folder, and the
//! counts again when they may have changed (`state/olderSettledThreads.ts`).

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::Context;
use ortres_client::store::OlderSettled;
use serde_json::{Value, json};

use crate::server::Server;

pub const METHOD: &str = "orchestration.getOlderSettledThreads";
/// `OLDER_SETTLED_PAGE_SIZE`.
pub const PAGE_SIZE: usize = 25;

struct Read {
    before: String,
    /// `None` for the counts.
    scope: Option<String>,
    result: Result<Value, String>,
}

/// The next page of a folder; a short page before means it starts again from the cut.
pub fn page_request(older: &OlderSettled, scope: &str, project_ids: &[String]) -> Value {
    let before = older
        .cursors
        .get(scope)
        .and_then(Clone::clone)
        .unwrap_or_else(|| json!({ "settledAt": older.before }));
    json!({ "before": before, "projectIds": project_ids, "limit": PAGE_SIZE })
}

pub struct Reads {
    pub loading: HashSet<String>,
    pub failed: HashSet<String>,
    /// The cut and list key the counts were last read for.
    counted: Option<(String, i64, u64)>,
    counting: bool,
    channel: (Sender<Read>, Receiver<Read>),
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            loading: HashSet::new(),
            failed: HashSet::new(),
            counted: None,
            counting: false,
            channel: channel(),
        }
    }
}

impl Reads {
    fn spawn(
        &mut self,
        server: &Server,
        ctx: &Context,
        before: String,
        scope: Option<String>,
        payload: Value,
    ) -> bool {
        let Some(session) = server.connection.session() else {
            return false;
        };
        let results = self.channel.0.clone();
        let ctx = ctx.clone();
        server.runtime().spawn(async move {
            let result = session
                .rpc()
                .call(METHOD, payload)
                .await
                .map_err(|error| error.to_string());
            // The window may be gone by now, and with it anyone to tell.
            let _ = results.send(Read {
                before,
                scope,
                result,
            });
            ctx.request_repaint();
        });
        true
    }

    pub fn load_page(
        &mut self,
        server: &Server,
        ctx: &Context,
        scope: &str,
        project_ids: &[String],
    ) {
        let shell = server.store.shell();
        let Some(older) = shell
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.older_settled.as_ref())
        else {
            return;
        };
        if self.loading.contains(scope) {
            return;
        }
        let request = page_request(older, scope, project_ids);
        let (before, name) = (older.before.clone(), Some(scope.to_owned()));
        if self.spawn(server, ctx, before, name, request) {
            self.loading.insert(scope.to_owned());
            self.failed.remove(scope);
        }
    }

    /// Reads the counts again once `key` no longer matches what they were read for.
    pub fn count(&mut self, server: &Server, ctx: &Context, key: u64) {
        let shell = server.store.shell();
        let Some(snapshot) = &shell.snapshot else {
            return;
        };
        let Some(older) = &snapshot.older_settled else {
            return;
        };
        let cut = (older.before.clone(), older.as_of_sequence);
        let counted = self
            .counted
            .as_ref()
            .filter(|(before, at, _)| *before == cut.0 && *at == cut.1);
        let exact = match counted {
            Some((_, _, held)) => *held == key,
            None => snapshot.sequence == older.as_of_sequence,
        };
        if exact {
            self.counted = Some((cut.0, cut.1, key));
        } else if !self.counting {
            let request = json!({ "before": { "settledAt": older.before }, "limit": 0 });
            if self.spawn(server, ctx, older.before.clone(), None, request) {
                self.counting = true;
                self.counted = Some((cut.0, cut.1, key));
            }
        }
    }

    /// Puts finished reads in the store.
    pub fn finish(&mut self, server: &Server) {
        while let Ok(read) = self.channel.1.try_recv() {
            let Some(scope) = read.scope else {
                self.counting = false;
                // A failed count waits for the next change.
                if let Ok(page) = read.result {
                    server.store.set_older_settled_counts(&read.before, &page);
                }
                continue;
            };
            self.loading.remove(&scope);
            match read.result {
                Ok(page) => {
                    server
                        .store
                        .add_older_settled_page(&read.before, &scope, PAGE_SIZE, page);
                }
                Err(_) => {
                    self.failed.insert(scope);
                }
            }
        }
    }
}
