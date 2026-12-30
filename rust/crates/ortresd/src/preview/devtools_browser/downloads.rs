//! `Download`: the files that Chrome saves into a folder of its browser.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use tempfile::TempDir;
use tokio::sync::watch;

use super::{CLOSED, js_error, lock, prefixed, started};
use crate::nested_defect::node_errno_text;
use crate::preview::server_browser::Download;
use crate::preview::server_browser_page::Error;

/// Of one browser.
#[derive(Default)]
pub(super) struct Downloads {
    /// Goes with the browser.
    folder: Mutex<Option<TempDir>>,
    /// Those still running, by Chrome's id, each with its context.
    running: Mutex<HashMap<String, (usize, Arc<DownloadHandle>)>>,
}

impl Downloads {
    /// Where Chrome is told to save.
    pub(super) fn folder(&self) -> Result<PathBuf, Error> {
        let mut folder = lock(&self.folder);
        if let Some(folder) = &*folder {
            return Ok(folder.path().to_owned());
        }
        let made = tempfile::Builder::new()
            .prefix("playwright-artifacts-")
            .tempdir()
            .map_err(|error| js_error(node_errno_text(&error)))?;
        let path = made.path().to_owned();
        *folder = Some(made);
        Ok(path)
    }

    /// `None` when downloads are not taken, as in a desktop's browser.
    pub(super) fn begun(
        &self,
        context: usize,
        id: &str,
        url: &str,
        suggested_filename: &str,
    ) -> Option<Arc<DownloadHandle>> {
        let path = lock(&self.folder).as_ref()?.path().join(id);
        let handle = Arc::new(DownloadHandle {
            url: url.to_owned(),
            suggested_filename: suggested_filename.to_owned(),
            path,
            ended: watch::Sender::new(None),
            deleted: AtomicBool::new(false),
        });
        lock(&self.running).insert(id.to_owned(), (context, Arc::clone(&handle)));
        Some(handle)
    }

    pub(super) fn ended(&self, id: &str, failure: Option<&str>) {
        if let Some((_, handle)) = lock(&self.running).remove(id) {
            handle.end(failure);
        }
    }

    /// Fails the downloads of a context that closed, or all.
    pub(super) fn stop(&self, context: Option<usize>) {
        lock(&self.running).retain(|_, (owner, handle)| {
            let stops = context.is_none_or(|context| context == *owner);
            if stops {
                handle.end(Some(CLOSED));
            }
            !stops
        });
    }

    pub(super) fn close(&self) {
        self.stop(None);
        drop(lock(&self.folder).take());
    }
}

pub(super) struct DownloadHandle {
    url: String,
    suggested_filename: String,
    path: PathBuf,
    /// Once it ended: why it failed, or `None`.
    ended: watch::Sender<Option<Option<String>>>,
    deleted: AtomicBool,
}

impl DownloadHandle {
    fn end(&self, failure: Option<&str>) {
        self.ended.send_replace(Some(failure.map(str::to_owned)));
    }

    fn failed(&self) -> impl Future<Output = Option<String>> + Send + 'static + use<> {
        let mut ended = self.ended.subscribe();
        async move {
            let ended = ended.wait_for(Option::is_some).await;
            match ended.as_deref() {
                Ok(Some(failure)) => failure.clone(),
                _ => Some(CLOSED.to_owned()),
            }
        }
    }
}

async fn on_disk(work: impl FnOnce() -> std::io::Result<()> + Send + 'static) -> Result<(), Error> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done.map_err(|error| js_error(node_errno_text(&error))),
        Err(error) => Err(js_error(error.to_string())),
    }
}

impl Download for DownloadHandle {
    fn url(&self) -> String {
        self.url.clone()
    }

    fn suggested_filename(&self) -> String {
        self.suggested_filename.clone()
    }

    fn failure(&self) -> BoxFuture<'static, Result<Option<String>, Error>> {
        self.failed().map(Ok).boxed()
    }

    fn save_as(&self, path: PathBuf) -> BoxFuture<'static, Result<(), Error>> {
        let deleted = self.deleted.load(Ordering::SeqCst);
        let (failed, from) = (self.failed(), self.path.clone());
        let saved = async move {
            if deleted {
                let message = "File already deleted. Save before deleting.";
                return Err(js_error(message));
            }
            if let Some(failure) = failed.await {
                return Err(js_error(failure));
            }
            on_disk(move || {
                if let Some(folder) = path.parent() {
                    std::fs::create_dir_all(folder)?;
                }
                std::fs::copy(from, path).map(|_| ())
            })
            .await
        };
        started(saved.map(|saved| saved.map_err(|error| prefixed("download.saveAs", error))))
    }

    fn delete(&self) -> BoxFuture<'static, Result<(), Error>> {
        let deleted = self.deleted.swap(true, Ordering::SeqCst);
        let (failed, path) = (self.failed(), self.path.clone());
        let gone = async move {
            let failure = failed.await;
            if deleted || failure.is_some() {
                return Ok(());
            }
            on_disk(move || std::fs::remove_file(path)).await
        };
        started(gone.map(|gone| gone.map_err(|error| prefixed("download.delete", error))))
    }
}
