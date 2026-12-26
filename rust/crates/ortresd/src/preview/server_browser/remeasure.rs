use std::path::Path;

use serde_json::json;
use sha2::{Digest, Sha256};

use super::report_loaded::clear_aborted_navigation;
use super::viewer_state::{
    CLIPBOARD_SCRIPT, CLIPBOARD_WORLD, DOWNLOAD_LIMIT, DOWNLOAD_MAX_BYTES, ServerDownload,
    TabState, blocking, page_error, reported_url,
};
use super::*;
use crate::preview::manager::{PreviewFileDownload, PreviewNavStatus};
use ortres_provider::acp_content::utf16_prefix;

/// `ServerTab["fileChooser"]`.
#[derive(Clone)]
pub(super) struct OpenFileChooser {
    pub id: String,
    pub chooser: Arc<dyn FileChooser>,
    pub accept: String,
    pub offered_to: Option<String>,
}

/// Saved downloads are indexed in memory, so an earlier run's files can never be opened again.
pub(super) async fn clear_downloads_root(downloads_root: &Path) {
    let root = downloads_root.to_owned();
    let removed = blocking(move || match std::fs::remove_dir_all(root) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    })
    .await;
    if let Err(cause) = removed {
        let error = ServerBrowserDownloadsCleanupError { cause };
        tracing::warn!(cause = ?error, "server preview could not clear earlier downloads");
    }
}

impl Inner {
    /// Tab ids are opaque server strings; hashing keeps them out of the path.
    pub(super) fn download_dir(&self, tab: &ServerTab) -> PathBuf {
        self.downloads_root
            .join(hex::encode(Sha256::digest(tab.key().as_bytes())))
    }

    pub(super) fn settle_stopped_navigation(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        generation: u64,
    ) {
        {
            let mut state = tab.state();
            if state.navigation_generation != generation || !state.loading {
                return;
            }
            clear_aborted_navigation(&mut state);
            state.loading = false;
        }
        if tab.page.url() == "about:blank" {
            self.report(tab, PreviewNavStatus::Idle);
        } else {
            self.detach(self.report_loaded(tab));
        }
    }

    pub(super) fn settle_aborted_navigation(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        generation: u64,
        url: &str,
        offered: Option<PreviewFileDownload>,
    ) {
        {
            let mut state = tab.state();
            if state.navigation_generation != generation {
                return;
            }
            state.loading = false;
        }
        if tab.page.url() != "about:blank" {
            self.detach(self.report_loaded(tab));
            return;
        }
        self.report(
            tab,
            PreviewNavStatus::LoadFailed {
                url: reported_url(url),
                title: String::new(),
                code: -3,
                description: "ERR_ABORTED".to_owned(),
                download: offered,
            },
        );
    }

    pub(super) fn save_download(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        download: Arc<dyn Download>,
    ) {
        let url = download.url();
        let navigation = {
            let mut state = tab.state();
            let navigation = state
                .aborted_navigation
                .as_ref()
                .filter(|aborted| aborted.url == url)
                .map(|aborted| aborted.generation);
            if navigation.is_some() {
                clear_aborted_navigation(&mut state);
            }
            navigation
        };
        let inner = Arc::clone(self);
        let tab = Arc::clone(tab);
        self.detach(async move {
            let offered = inner
                .store_download(&tab, download.as_ref(), navigation)
                .await;
            if let Some(generation) = navigation
                && !tab.state().closing
            {
                inner.settle_aborted_navigation(&tab, generation, &url, offered);
            }
            // saveAs copies the artifact; cached profile contexts otherwise retain the original.
            let _ = download.delete().await;
        });
    }

    /// The saved download, when the tab can offer it.
    async fn store_download(
        &self,
        tab: &Arc<ServerTab>,
        download: &dyn Download,
        navigation: Option<u64>,
    ) -> Option<PreviewFileDownload> {
        let id = uuid::Uuid::new_v4().to_string();
        let path = self.download_dir(tab).join(&id);
        match self.write_download(tab, download, &id, &path).await {
            Ok(Some(saved)) => {
                let shown_in_tab = navigation
                    .is_some_and(|generation| tab.state().navigation_generation == generation)
                    && tab.page.url() == "about:blank";
                if !shown_in_tab && let Some(controller) = tab.controlling_viewer() {
                    controller.push(ServerBrowserViewerOutput::Download {
                        id: id.clone(),
                        file_name: saved.file_name.clone(),
                        size_bytes: saved.size_bytes,
                    });
                }
                Some(PreviewFileDownload {
                    id,
                    file_name: saved.file_name,
                })
            }
            Ok(None) => None,
            Err(cause) => {
                let _ = blocking(move || std::fs::remove_file(path)).await;
                tracing::warn!(cause = %cause, "server preview download failed");
                None
            }
        }
    }

    async fn write_download(
        &self,
        tab: &Arc<ServerTab>,
        download: &dyn Download,
        id: &str,
        path: &Path,
    ) -> Result<Option<ServerDownload>, SharedError> {
        if download
            .failure()
            .await
            .map_err(page_error)?
            .is_some_and(|failure| !failure.is_empty())
        {
            return Ok(None);
        }
        let dir = self.download_dir(tab);
        blocking(move || {
            std::fs::create_dir_all(&dir)?;
            // The mode also has to change on a folder that already exists, such as one an older
            // build made.
            restrict(&dir, 0o700)
        })
        .await?;
        download
            .save_as(path.to_owned())
            .await
            .map_err(page_error)?;
        let saved_path = path.to_owned();
        let size_bytes = blocking(move || {
            // saveAs copies with the process umask; a download should stay readable by its owner only.
            restrict(&saved_path, 0o600)?;
            Ok(std::fs::metadata(&saved_path)?.len())
        })
        .await?;
        let file_name = utf16_prefix(&download.suggested_filename(), 255).to_owned();
        let saved = ServerDownload {
            id: id.to_owned(),
            file_name: if file_name.is_empty() {
                "download".to_owned()
            } else {
                file_name
            },
            path: path.to_owned(),
            size_bytes,
            url: reported_url(&download.url()),
            completed_at: self.now_iso(),
        };
        let evicted: Option<Vec<ServerDownload>> = {
            let mut state = tab.state();
            if state.closing || size_bytes > DOWNLOAD_MAX_BYTES {
                None
            } else {
                state.downloads.push(saved.clone());
                let excess = state.downloads.len().saturating_sub(DOWNLOAD_LIMIT);
                Some(state.downloads.drain(..excess).collect())
            }
        };
        let kept = evicted.is_some();
        let unwanted: Vec<PathBuf> = match evicted {
            Some(evicted) => evicted.into_iter().map(|download| download.path).collect(),
            None => vec![path.to_owned()],
        };
        let _ = blocking(move || {
            for path in unwanted {
                let _ = std::fs::remove_file(path);
            }
            Ok(())
        })
        .await;
        Ok(kept.then_some(saved))
    }

    pub(super) async fn offer_file_chooser(tab: &Arc<ServerTab>, chooser: Arc<dyn FileChooser>) {
        let replaces = tab.state().file_chooser.is_some();
        let accept = chooser
            .accept_attribute()
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        if !is_file_chooser_current(chooser.as_ref()).await {
            return;
        }
        let mut state = tab.state();
        if replaces {
            close_file_chooser(&mut state);
        }
        state.file_chooser = Some(OpenFileChooser {
            id: uuid::Uuid::new_v4().to_string(),
            chooser,
            accept: utf16_prefix(&accept, 1024).to_owned(),
            offered_to: None,
        });
        push_open_file_chooser(tab, &mut state);
    }

    pub(super) fn push_file_chooser(tab: &ServerTab) {
        push_open_file_chooser(tab, &mut tab.state());
    }

    /// A picker belongs to one document; a navigation that replaces it closes the picker.
    pub(super) fn close_replaced_file_chooser(&self, tab: &Arc<ServerTab>) {
        let Some(open) = tab.state().file_chooser.clone() else {
            return;
        };
        let tab = Arc::clone(tab);
        self.detach(async move {
            if is_file_chooser_current(open.chooser.as_ref()).await {
                return;
            }
            let mut state = tab.state();
            if state
                .file_chooser
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(&current.chooser, &open.chooser))
            {
                close_file_chooser(&mut state);
            }
        });
    }

    async fn set_chooser_files(&self, input: AnswerFileChooserInput) -> Result<bool, SharedError> {
        let Some(tab) = self.tab(&input.thread_id, &input.tab_id) else {
            return Ok(false);
        };
        let Some(open) = tab.state().file_chooser.clone() else {
            return Ok(false);
        };
        if open.id != input.chooser_id
            || open.offered_to.is_none()
            || open.offered_to != tab.control.controller()
        {
            return Ok(false);
        }
        if !input.files.is_empty() {
            let mut files = input.files;
            if !open.chooser.is_multiple() {
                files.truncate(1);
            }
            open.chooser
                .set_files(ChooserFiles::Buffers(files))
                .await
                .map_err(page_error)?;
        }
        close_answered_file_chooser(&tab, &open);
        Ok(true)
    }

    pub(super) async fn upload_files(&self, tab: &Arc<ServerTab>, input: Value) -> OperationResult {
        let paths: Vec<String> = input
            .get("paths")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if let Some(relative) = paths.iter().find(|path| !Path::new(path).is_absolute()) {
            return Err(operation_error(
                "PreviewAutomationExecutionError",
                format!("Upload paths must be absolute: {relative}"),
            ));
        }
        let timeout = input
            .get("timeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(NAVIGATION_TIMEOUT_MS);
        if self
            .page_operations
            .set_input_files(Arc::clone(&tab.page), input)
            .await?
        {
            return Ok(None);
        }
        let Some(open) = tab.state().file_chooser.clone() else {
            return Err(operation_error(
                "PreviewAutomationExecutionError",
                "No file picker is open. Click the page's upload control first, or pass the file input's locator.",
            ));
        };
        if paths.len() > 1 && !open.chooser.is_multiple() {
            return Err(operation_error(
                "PreviewAutomationExecutionError",
                "This file picker accepts one file.",
            ));
        }
        if !paths.is_empty() {
            open.chooser
                .set_files(ChooserFiles::Paths { paths, timeout })
                .await
                .map_err(page_error)?;
        }
        close_answered_file_chooser(tab, &open);
        Ok(None)
    }

    pub(super) async fn prepare_context(
        &self,
        context: &dyn BrowserContext,
    ) -> Result<(), SharedError> {
        if !lock(&self.state).prepared_contexts.insert(context.id()) {
            return Ok(());
        }
        context
            .grant_permissions(&["clipboard-write"])
            .await
            .map_err(page_error)
    }

    pub(super) async fn record_copies(cdp: &dyn BrowserCdpSession) -> Result<(), String> {
        // Scripts for new documents run only while this session's Page domain is on.
        cdp.send("Page.enable", json!({})).await?;
        cdp.send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({
                "source": CLIPBOARD_SCRIPT,
                "worldName": CLIPBOARD_WORLD,
                "runImmediately": true,
            }),
        )
        .await?;
        Ok(())
    }

    /// Out-of-process frames need their own copy-recording session until target closure.
    pub(super) fn record_frame_copies(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        frame: Arc<dyn Frame>,
    ) {
        if frame.id() == tab.page.main_frame().id()
            || tab.state().frame_sessions.contains_key(&frame.id())
        {
            return;
        }
        let opening = tab.page.context().new_frame_cdp_session(frame.as_ref());
        let inner = Arc::clone(self);
        let tab = Arc::clone(tab);
        self.detach(async move {
            let Ok(cdp) = opening.await else {
                return;
            };
            let recorded = {
                let mut state = tab.state();
                let recorded =
                    state.frame_sessions.contains_key(&frame.id()) || frame.is_detached();
                if !recorded {
                    state.frame_sessions.insert(frame.id(), Arc::clone(&cdp));
                }
                recorded
            };
            if recorded {
                let _ = cdp.detach().await;
                return;
            }
            inner.follow_frame_session(&tab, &frame, &cdp);
            let _ = Self::record_copies(cdp.as_ref()).await;
        });
    }

    /// A frame that moves to another process closes its session and needs a new one.
    fn follow_frame_session(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        frame: &Arc<dyn Frame>,
        cdp: &Arc<dyn BrowserCdpSession>,
    ) {
        let (inner, tab, frame) = (Arc::downgrade(self), Arc::downgrade(tab), Arc::clone(frame));
        let session = Arc::downgrade(cdp);
        cdp.on(
            "close",
            Box::new(move |_| {
                let (Some(inner), Some(tab)) = (inner.upgrade(), tab.upgrade()) else {
                    return;
                };
                {
                    let mut state = tab.state();
                    if !state
                        .frame_sessions
                        .get(&frame.id())
                        .is_some_and(|current| {
                            std::ptr::addr_eq(Arc::as_ptr(current), session.as_ptr())
                        })
                    {
                        return;
                    }
                    state.frame_sessions.shift_remove(&frame.id());
                }
                if !frame.is_detached() {
                    inner.record_frame_copies(&tab, Arc::clone(&frame));
                }
            }),
        );
    }
}

impl ServerBrowser {
    pub async fn answer_file_chooser(&self, input: AnswerFileChooserInput) -> bool {
        self.inner.set_chooser_files(input).await.unwrap_or(false)
    }

    pub fn open_download(
        &self,
        thread_id: &str,
        tab_id: &str,
        download_id: &str,
    ) -> Option<OpenedDownload> {
        self.inner
            .tab(thread_id, tab_id)?
            .state()
            .downloads
            .iter()
            .find(|candidate| candidate.id == download_id)
            .map(|download| OpenedDownload {
                path: download.path.clone(),
                file_name: download.file_name.clone(),
            })
    }
}

/// Not `isConnected`: upload helpers often click an input never added to the page.
async fn is_file_chooser_current(chooser: &dyn FileChooser) -> bool {
    chooser.owns_current_document().await.unwrap_or(false)
}

fn push_open_file_chooser(tab: &ServerTab, state: &mut TabState) {
    let controller = tab.control.controller();
    let Some(viewer) = state
        .viewers
        .iter()
        .find(|viewer| Some(&viewer.id) == controller.as_ref())
        .cloned()
    else {
        return;
    };
    let Some(open) = &mut state.file_chooser else {
        return;
    };
    if open.offered_to.as_ref() != Some(&viewer.id) {
        let previous_id = std::mem::replace(&mut open.id, uuid::Uuid::new_v4().to_string());
        if open.offered_to.replace(viewer.id.clone()).is_some() {
            for viewer in &state.viewers {
                viewer.push(ServerBrowserViewerOutput::FileChooserClosed {
                    id: previous_id.clone(),
                });
            }
        }
    }
    viewer.push(ServerBrowserViewerOutput::FileChooser {
        id: open.id.clone(),
        multiple: open.chooser.is_multiple(),
        accept: open.accept.clone(),
    });
}

fn close_file_chooser(state: &mut TabState) {
    let Some(open) = state.file_chooser.take() else {
        return;
    };
    for viewer in &state.viewers {
        viewer.push(ServerBrowserViewerOutput::FileChooserClosed {
            id: open.id.clone(),
        });
    }
}

/// Closes the picker unless another one, or another offer of it, took its place meanwhile.
fn close_answered_file_chooser(tab: &ServerTab, answered: &OpenFileChooser) {
    let mut state = tab.state();
    if state
        .file_chooser
        .as_ref()
        .is_some_and(|open| open.id == answered.id)
    {
        close_file_chooser(&mut state);
    }
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn restrict(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    Ok(())
}
