//! Posting a comment, written on the changes of a chat, to the chat's pull request.

use std::sync::Arc;

use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde_json::Value;

use super::model::{Progress, on_pull_request, pending_comment};
use super::{
    SUBMIT, document, drafts, next_id, read_page, review_key, review_of_one, sending,
    takes_one_comment,
};
use crate::live::commands::notify;
use crate::live::{self, Live};
use crate::screens::pull_requests::code::strings as copy;
use crate::screens::pull_requests::detail::model::{Detail, Reference, Target, readable_failure};
use crate::screens::pull_requests::detail::{allowed, decode};
use crate::screens::thread::panel::diff::comment::Comment;
use crate::screens::thread::panel::diff::patch::Document;

const DETAIL: &str = "pullRequests.detail";

enum State {
    Reading,
    Failed(String),
    Ready {
        detail: Box<Detail>,
        document: Arc<Document>,
    },
}

/// The pull request of a chat, as far as a comment on its lines needs it.
pub struct FromChat {
    reference: Option<Reference>,
    state: State,
    /// A late answer cannot replace a newer one.
    turn: u64,
}

/// The pull request that `link` of a thread names.
fn reference(link: &Value, cx: &App) -> Option<Reference> {
    let text = |key: &str| link[key].as_str().map(str::to_owned);
    let target = Target {
        project_id: None,
        host: text("host"),
        repository: text("repository")?,
        number: link["number"].as_u64()?,
        url: text("url"),
    };
    let shell = Live::get(cx)?.shell();
    let projects = shell.iter().filter_map(|shell| shell.snapshot.as_ref());
    target.resolve(projects.flat_map(|it| it.projects.iter().map(|row| row.value())))
}

impl FromChat {
    pub fn new() -> Self {
        Self {
            reference: None,
            state: State::Reading,
            turn: 0,
        }
    }

    /// Takes the thread's pull request. Says whether there is one that may be written to.
    pub fn follow(&mut self, link: Option<&Value>, cx: &mut Context<Self>) -> bool {
        let found = link.and_then(|link| reference(link, cx));
        if found != self.reference {
            self.reference = found;
            self.state = State::Reading;
            self.turn += 1;
        }
        self.reference.is_some() && allowed(SUBMIT, cx)
    }

    /// Reads the pull request as it is now, for the comment that is being written.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = self.reference.clone() else {
            return;
        };
        self.turn += 1;
        self.state = State::Reading;
        let turn = self.turn;
        live::run(
            cx,
            move |data| async move {
                let asked = reference.with(serde_json::json!({ "allowStale": false }));
                let detail = data.call(None, DETAIL, asked).await?;
                let detail = decode::<Detail>(DETAIL, detail)?;
                let mut payload = reference.payload();
                let mut patches = Vec::new();
                loop {
                    let page = read_page(data.clone(), payload.clone(), patches, false).await?;
                    patches = page.patches;
                    match page.next {
                        Some(next) => payload["cursor"] = Value::from(next),
                        None => break,
                    }
                }
                Ok((detail, document(&patches, false)))
            },
            move |this: &mut Self, result, cx| {
                if this.turn != turn {
                    return;
                }
                this.state = match result {
                    Ok((detail, document)) => State::Ready {
                        detail: Box::new(detail),
                        document: Arc::new(document),
                    },
                    Err(error) => State::Failed(readable_failure(&error, copy::COMMENT_REFUSED)),
                };
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Why `comment` cannot be posted, if so.
    pub fn refusal(&self, comment: &Comment) -> Option<SharedString> {
        match &self.state {
            State::Reading => Some(copy::READING_PULL_REQUEST.into()),
            State::Failed(reason) => Some(reason.clone().into()),
            State::Ready { detail, .. } if !takes_one_comment(detail) => {
                Some(copy::MAY_NOT_COMMENT.into())
            }
            State::Ready { document, .. } => on_pull_request(document, comment)
                .is_none()
                .then(|| copy::NOT_IN_PULL_REQUEST.into()),
        }
    }

    pub fn post(&mut self, comment: &Comment, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let (Some(reference), State::Ready { detail, document }) = (&self.reference, &self.state)
        else {
            return;
        };
        let ranges = detail.capabilities.review.range_comment;
        let pending = on_pull_request(document, comment)
            .and_then(|comment| pending_comment(1, document, &comment, ranges));
        let Some(mut pending) = pending else {
            return;
        };
        let payload = review_of_one(reference, &pending, detail.head_sha.as_deref());
        let key = review_key(reference);
        // Kept before it is sent: this panel may be closed, or the app, before the host answers.
        pending.progress = Progress::Sending;
        let kept = sending::drafts_file(cx).is_some_and(|path| {
            let Some(mut comments) = sending::held(&key, cx) else {
                return false;
            };
            pending.id = next_id(&comments);
            comments.push(pending.clone());
            drafts::store(&path, &key, &comments).is_ok()
        });
        let ids = if kept { vec![pending.id] } else { Vec::new() };
        sending::send(cx, key, ids, payload, move |_, result, cx| {
            let Err(error) = result else {
                let note = Notification::success(pending.place).title(copy::COMMENT_POSTED);
                notify(window, note, cx);
                return;
            };
            let reason = readable_failure(&error, copy::COMMENT_REFUSED);
            let text = if kept {
                copy::KEPT_AS_PENDING.replace("{reason}", &reason)
            } else {
                format!("{reason}\n{}", pending.body)
            };
            let note = Notification::error(text).title(copy::COMMENT_NOT_POSTED);
            notify(window, note, cx);
        });
    }

    /// A pull request that was read, for tests.
    #[cfg(test)]
    pub(super) fn ready(reference: Reference, detail: Detail, document: Document) -> Self {
        Self {
            reference: Some(reference),
            state: State::Ready {
                detail: Box::new(detail),
                document: Arc::new(document),
            },
            turn: 0,
        }
    }
}
