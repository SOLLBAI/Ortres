//! Comments on their way to the host. The drafts file is settled when the host answers, also
//! when the page that sent them is gone, and no page can send them a second time meanwhile.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::*;
use serde_json::Value;

use super::model::{PendingComment, Progress};
use super::{SUBMIT, drafts, is_refusal};
use crate::data::DataError;
use crate::live;

/// The comments on their way, by review key and number.
#[derive(Default)]
struct OnTheWay(HashSet<(String, u64)>);

impl Global for OnTheWay {}

pub fn drafts_file(cx: &App) -> Option<PathBuf> {
    live::Live::get(cx)?.preferences().beside(drafts::FILE)
}

/// The comments of `key` as the file has them, those on their way marked so. `None` where there
/// is no file that can be read.
pub fn held(key: &str, cx: &App) -> Option<Vec<PendingComment>> {
    let mut comments = drafts::try_load(&drafts_file(cx)?, key)?;
    mark(&mut comments, key, cx);
    Some(comments)
}

pub fn mark(comments: &mut [PendingComment], key: &str, cx: &App) {
    let Some(ways) = cx.try_global::<OnTheWay>() else {
        return;
    };
    for comment in comments {
        if ways.0.contains(&(key.to_owned(), comment.id)) {
            comment.progress = Progress::Sending;
        }
    }
}

/// What the host's answer makes of the comments `ids`.
pub fn settle(comments: &mut Vec<PendingComment>, ids: &[u64], result: &Result<Value, DataError>) {
    let Err(error) = result else {
        comments.retain(|comment| !ids.contains(&comment.id));
        return;
    };
    let progress = if is_refusal(error) {
        Progress::Waiting
    } else {
        Progress::Unsure
    };
    for comment in comments {
        if ids.contains(&comment.id) {
            comment.progress = progress;
        }
    }
}

/// Submits `payload`, which carries the comments `ids` of `key`. The caller has kept them as
/// [`Progress::Sending`].
pub fn send<V: 'static>(
    cx: &mut Context<V>,
    key: String,
    ids: Vec<u64>,
    payload: Value,
    done: impl FnOnce(&mut V, Result<Value, DataError>, &mut Context<V>) + 'static,
) {
    let request = live::request(cx, move |data| async move {
        data.call(None, SUBMIT, payload).await
    });
    let ways = &mut cx.default_global::<OnTheWay>().0;
    ways.extend(ids.iter().map(|id| (key.clone(), *id)));
    cx.spawn(async move |this, cx| {
        let result = request.await;
        cx.update(|cx| {
            let ways = &mut cx.default_global::<OnTheWay>().0;
            for id in &ids {
                ways.remove(&(key.clone(), *id));
            }
            let Some(path) = drafts_file(cx) else {
                return;
            };
            if let Some(mut comments) = held(&key, cx) {
                settle(&mut comments, &ids, &result);
                // The page that is still there says when the file cannot be written.
                let _ = drafts::store(&path, &key, &comments);
            }
        });
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
}
