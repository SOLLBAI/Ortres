//! Loads what the server left out of an opened step (`useTurnItemDetail` in the web app).

use eframe::egui::Ui;
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::tool_detail::{Fetch, Fetched, Notes, output};
use super::{Request, Shown, body};
use crate::i18n::I18n;
use crate::server::Server;

const GET_TURN_ITEM: &str = "orchestration.getTurnItem";

fn request(fetch: &Fetch) -> Value {
    json!({
        "threadId": &*fetch.thread,
        "itemId": &*fetch.item,
        "revision": fetch.revision,
    })
}

fn failure(error: &str) -> Fetched {
    // The web app's message has an element inside, which these catalogs cannot look up.
    Fetched::Failed(format!("Couldn't load output: {error}"))
}

fn read(reply: Value, notes: &Notes, gone: &str) -> Fetched {
    let Value::Object(mut reply) = reply else {
        return failure("The server sent an unknown answer.");
    };
    match reply.remove("item") {
        Some(item) if !item.is_null() => Fetched::Loaded(output(&Row::from(item), notes).into()),
        _ => failure(gone),
    }
}

impl Shown {
    pub(super) fn load_details(&mut self, ui: &Ui, server: &Server, i18n: &I18n, fetch: Fetch) {
        let details = self.body.details();
        // Asked again by the next frame, which a new connection draws.
        let Some(session) = server.connection.session() else {
            return;
        };
        {
            let mut held = body::lock(&details);
            if held.contains_key(&fetch) {
                return;
            }
            // An older version of the step.
            held.retain(|other, _| other.item != fetch.item);
            held.insert(fetch.clone(), Fetched::Loading);
        }
        let ctx = ui.ctx().clone();
        let notes = Notes::of_loaded(i18n);
        let gone = i18n.t("Output is no longer available.");
        let task = server.runtime().spawn(async move {
            let reply = session.rpc().call(GET_TURN_ITEM, request(&fetch)).await;
            let fetched = match reply {
                Ok(reply) => read(reply, &notes, &gone),
                Err(error) => failure(&error.to_string()),
            };
            // Closed meanwhile.
            if let Some(held) = body::lock(&details).get_mut(&fetch) {
                *held = fetched;
            }
            ctx.request_repaint();
        });
        self.requests.retain(|request| !request.0.is_finished());
        self.requests.push(Request(task.abort_handle()));
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_the_item_where_it_was_made() {
        let fetch = Fetch {
            thread: "t".into(),
            item: "i".into(),
            revision: "live".into(),
        };
        assert_eq!(
            request(&fetch),
            json!({"threadId": "t", "itemId": "i", "revision": "live"})
        );
    }

    #[test]
    fn shows_the_output_or_why_there_is_none() {
        let notes = Notes::of_loaded(&I18n::default());
        let loaded = read(
            json!({"item": {"type": "command_execution", "output": "hi"}}),
            &notes,
            "",
        );
        let Fetched::Loaded(blocks) = loaded else {
            panic!("{loaded:?}");
        };
        assert_eq!(&*blocks[0].text, "hi");
        let gone = Fetched::Failed("Couldn't load output: gone".into());
        assert_eq!(read(json!({"item": null}), &notes, "gone"), gone);
    }
}
