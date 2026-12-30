//! `ProgressController`: a call's timeout and the log its error ends with.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;

use super::connection::until_true;
use super::page::Page;
use super::{js_error, lock, prefixed, started};
use crate::preview::server_browser_page::Error;

pub(super) const PAGE_CRASHED: &str = "Page crashed";

#[derive(Clone)]
pub(super) struct Progress {
    /// In milliseconds; 0 is none.
    pub(super) timeout: f64,
    log: Arc<Mutex<Vec<String>>>,
}

impl Progress {
    pub(super) fn new(timeout: f64) -> Self {
        Self {
            timeout,
            log: Arc::default(),
        }
    }

    pub(super) fn log(&self, line: impl Into<String>) {
        lock(&self.log).push(line.into());
    }

    fn describe(&self, error: Error) -> Error {
        let log = lock(&self.log).clone();
        if log.is_empty() {
            return error;
        }
        let lines = compress(&log).join("\n");
        Error {
            message: format!("{}\nCall log:\n{lines}\n", error.message),
            ..error
        }
    }
}

/// `retryWithProgressAndBackoff`'s waits.
pub(super) fn backoff(timeout: f64) -> Vec<u64> {
    let mut waits = vec![0, 20, 50, 100, 100, 500];
    while timeout > 0.0
        && waits.len() > 1
        && waits
            .last()
            .is_some_and(|last| *last as f64 > timeout / 5.0)
    {
        waits.pop();
    }
    waits
}

pub(super) async fn pause(ms: u64) {
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// `compressCallLog`: indents the lines, and shows lines that repeat once, with their count.
pub(super) fn compress(log: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut at = 0;
    while at < log.len() {
        let rest = &log[at..];
        let (mut length, mut count) = (1, 1);
        for size in 1..=rest.len() / 2 {
            let block = &rest[..size];
            let repeats = rest
                .chunks_exact(size)
                .take_while(|chunk| *chunk == block)
                .count();
            if repeats > 1 && repeats * size > count * length {
                (length, count) = (size, repeats);
            }
        }
        for (index, line) in rest[..length].iter().enumerate() {
            let text = line.trim();
            let indent = &line[..line.len() - line.trim_start().len()];
            let mark = match (count, index) {
                (1, _) => "- ".to_owned(),
                (_, 0) => format!("{count} × "),
                _ => format!("{}- ", " ".repeat(count.to_string().len() + 1)),
            };
            lines.push(format!("  {indent}{mark}{text}"));
        }
        at += length * count;
    }
    lines
}

impl Page {
    /// Runs one call of Playwright's client, named `api`.
    pub(super) fn run<T, Work>(
        self: &Arc<Self>,
        api: &'static str,
        timeout: f64,
        work: impl FnOnce(Arc<Self>, Progress) -> Work,
    ) -> BoxFuture<'static, Result<T, Error>>
    where
        T: Send + 'static,
        Work: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let progress = Progress::new(timeout);
        let work = work(Arc::clone(self), progress.clone());
        let crashed = until_true(self.crashed.subscribe());
        started(async move {
            let done = async move {
                tokio::select! {
                    biased;
                    done = work => done,
                    () = crashed => Err(js_error(PAGE_CRASHED)),
                }
            };
            let done = if timeout > 0.0 {
                let limit = Duration::from_secs_f64((timeout / 1000.0).min(1e9));
                tokio::time::timeout(limit, done).await.unwrap_or_else(|_| {
                    Err(Error {
                        name: "TimeoutError".to_owned(),
                        message: format!("Timeout {timeout}ms exceeded."),
                    })
                })
            } else {
                done.await
            };
            done.map_err(|error| prefixed(api, progress.describe(error)))
        })
    }
}
