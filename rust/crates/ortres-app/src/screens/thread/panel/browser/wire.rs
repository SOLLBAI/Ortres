//! What the streamed tabs ask of the live server beyond single calls.

use std::future::Future;
use std::sync::Arc;

use gpui_kit::*;
use ortres_client::connection::Session;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::live::Live;

struct Abort(tokio::task::JoinHandle<()>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub fn server(cx: &App) -> Option<(Arc<Session>, tokio::runtime::Handle)> {
    let data = Live::get(cx)?.data()?;
    let session = data.environment(None).ok()?.session()?;
    Some((session, data.runtime().clone()))
}

/// Every value of a stream method, in order, while the task lives. `None` without a server.
pub fn follow<V: 'static>(
    method: &'static str,
    payload: Value,
    on_value: fn(&mut V, Value, &mut Context<V>),
    cx: &mut Context<V>,
) -> Option<Task<()>> {
    let (session, runtime) = server(cx)?;
    let (sender, mut values) = mpsc::unbounded_channel();
    let task = runtime.spawn(async move {
        let Ok(mut stream) = session.rpc().subscribe(method, payload).await else {
            return;
        };
        while let Some(Ok(chunk)) = stream.next().await {
            for value in chunk {
                if sender.send(value).is_err() {
                    return;
                }
            }
        }
    });
    let abort = Abort(task);
    Some(cx.spawn(async move |this, cx| {
        let _abort = abort;
        while let Some(value) = values.recv().await {
            if this
                .update(cx, |this, cx| on_value(this, value, cx))
                .is_err()
            {
                break;
            }
        }
    }))
}

/// Runs `request` with the server's session off the window's thread, then `done` on the view.
pub fn request<V, T, F>(
    cx: &mut Context<V>,
    request: impl FnOnce(Arc<Session>) -> F,
    done: impl FnOnce(&mut V, T, &mut Context<V>) + 'static,
) where
    V: 'static,
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let Some((session, runtime)) = server(cx) else {
        return;
    };
    let answer = runtime.spawn(request(session));
    cx.spawn(async move |this, cx| {
        if let Ok(answer) = answer.await {
            let _ = this.update(cx, |this, cx| done(this, answer, cx));
        }
    })
    .detach();
}
