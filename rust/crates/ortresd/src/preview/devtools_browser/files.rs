//! `setInputFiles`, and the `FileChooser` that a page's file input opens.

use std::path::absolute;
use std::sync::{Arc, Weak};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_forge::auth_utils::base64_url_encode;
use serde_json::{Value, json};

use super::frames::FrameHandle;
use super::page::Page;
use super::script::{Failure, Held, NOT_CONNECTED, Scope, value};
use super::{CLOSED, js_error, lock, prefixed};
use crate::assets::mime_types;
use crate::nested_defect::node_errno_text;
use crate::preview::server_browser::{ChooserFiles, FileChooser};
use crate::preview::server_browser_page::Error;

const MAX_BUFFERED_BYTES: usize = 50 * 1024 * 1024;

/// What a file input is given.
pub(super) enum InputFiles {
    /// Playwright's payloads, whose bytes go through the page.
    Payloads(Vec<Value>),
    Paths(Vec<String>),
    Folder(String),
}

/// `Buffer.toString("base64")`, without the padding `atob` does not need.
fn base64(bytes: &[u8]) -> String {
    base64_url_encode(bytes).replace('-', "+").replace('_', "/")
}

fn sort_paths(paths: Vec<String>) -> Result<InputFiles, Error> {
    let (mut files, mut folder) = (Vec::new(), None);
    for path in paths {
        let failed = |error| js_error(format!("{}, stat '{path}'", node_errno_text(&error)));
        let metadata = std::fs::metadata(&path).map_err(failed)?;
        let resolved = absolute(&path).map_err(failed)?;
        let resolved = resolved.to_string_lossy().into_owned();
        if !metadata.is_dir() {
            files.push(resolved);
        } else if folder.replace(resolved).is_some() {
            return Err(js_error("Multiple directories are not supported"));
        }
    }
    match folder {
        Some(folder) if files.is_empty() => Ok(InputFiles::Folder(folder)),
        Some(_) => Err(js_error(
            "File paths must be all files or a single directory",
        )),
        None => Ok(InputFiles::Paths(files)),
    }
}

impl InputFiles {
    pub(super) async fn read(files: ChooserFiles) -> Result<Self, Error> {
        match files {
            ChooserFiles::Paths { paths, .. } => {
                tokio::task::spawn_blocking(move || sort_paths(paths))
                    .await
                    .unwrap_or_else(|error| Err(js_error(error.to_string())))
            }
            ChooserFiles::Buffers(files) => {
                let size: usize = files.iter().map(|file| file.buffer.len()).sum();
                if size >= MAX_BUFFERED_BYTES {
                    return Err(js_error(
                        "Cannot set buffer larger than 50Mb, please write it to a file and pass its path instead.",
                    ));
                }
                let payloads = files.into_iter().map(|file| {
                    let mime_type = Some(file.mime_type.as_str()).filter(|kind| !kind.is_empty());
                    let mime_type = mime_type.or_else(|| mime_types::get_type(&file.name));
                    json!({
                        "name": file.name,
                        "mimeType": mime_type.unwrap_or("application/octet-stream"),
                        "buffer": base64(&file.buffer),
                    })
                });
                Ok(Self::Payloads(payloads.collect()))
            }
        }
    }

    /// `_setInputFiles`. `false` when the page replaced the element.
    pub(super) async fn put_into(&self, element: &Held) -> Result<bool, Failure> {
        let multiple = match self {
            Self::Payloads(files) => files.len() > 1,
            Self::Paths(paths) => paths.len() > 1,
            Self::Folder(_) => false,
        };
        let is_folder = matches!(self, Self::Folder(_));
        let input = element.hold("fileInput", vec![value(multiple), value(is_folder)]);
        let input = match input.await {
            Ok(Ok(input)) => input,
            Ok(Err(_)) | Err(Failure::Lost(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        match self {
            Self::Payloads(files) => {
                let set = input.answer("setFiles", vec![value(files.clone())]).await?;
                Ok(set != NOT_CONNECTED)
            }
            Self::Paths(paths) => set_paths(&input, paths).await.map(|()| true),
            Self::Folder(path) => {
                // Chrome lists the folder after it answered.
                let listed = async {
                    let _ = input.ask("nextInput", Vec::new()).await;
                    Ok::<_, Failure>(())
                };
                let set = set_paths(&input, std::slice::from_ref(path));
                tokio::try_join!(listed, set).map(|_| true)
            }
        }
    }
}

async fn set_paths(input: &Held, paths: &[String]) -> Result<(), Failure> {
    let params = json!({ "objectId": input.id(), "files": paths });
    let session = &input.scope.world.session;
    let set = session.call("DOM.setFileInputFiles", params).await;
    set.map(|_| ())
        .map_err(|error| Failure::Fatal(error.into()))
}

struct FileChooserHandle {
    page: Weak<Page>,
    element: Arc<Held>,
    multiple: bool,
}

impl FileChooserHandle {
    /// Asks the element, as a method of Playwright's client named `api`.
    fn ask<T: Send + 'static>(
        &self,
        api: &'static str,
        method: &'static str,
        read: impl FnOnce(Value) -> T + Send + 'static,
    ) -> BoxFuture<'static, Result<T, Error>> {
        let element = Arc::clone(&self.element);
        self.run(api, 0.0, async move {
            Ok(read(element.ask(method, Vec::new()).await?))
        })
    }

    fn run<T: Send + 'static>(
        &self,
        api: &'static str,
        timeout: f64,
        work: impl Future<Output = Result<T, Error>> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, Error>> {
        match self.page.upgrade() {
            Some(page) => page.run(api, timeout, |_, _| work),
            None => async move { Err(prefixed(api, js_error(CLOSED))) }.boxed(),
        }
    }
}

impl FileChooser for FileChooserHandle {
    fn is_multiple(&self) -> bool {
        self.multiple
    }

    fn accept_attribute(&self) -> BoxFuture<'static, Result<Option<String>, Error>> {
        self.ask("elementHandle.getAttribute", "accept", |accept| {
            accept.as_str().map(str::to_owned)
        })
    }

    fn owns_current_document(&self) -> BoxFuture<'static, Result<bool, Error>> {
        self.ask("elementHandle.evaluate", "isInDocument", |is| is == true)
    }

    fn set_files(&self, files: ChooserFiles) -> BoxFuture<'static, Result<(), Error>> {
        let timeout = match &files {
            ChooserFiles::Paths { timeout, .. } => Some(*timeout as f64),
            ChooserFiles::Buffers(_) => self.page.upgrade().map(|page| page.timeout_ms()),
        };
        let element = Arc::clone(&self.element);
        self.run(
            "fileChooser.setFiles",
            timeout.unwrap_or_default(),
            async move {
                let files = InputFiles::read(files).await?;
                if files.put_into(&element).await? {
                    Ok(())
                } else {
                    Err(js_error("Element is not attached to the DOM"))
                }
            },
        )
    }
}

impl Page {
    /// Tells of the file input that Chrome would have opened a picker for.
    pub(super) async fn offer_file_chooser(self: Arc<Self>, frame: Arc<FrameHandle>, node: i64) {
        let opened = async {
            let scope = Scope::of(&self, &frame).await?;
            let params = json!({
                "backendNodeId": node,
                "executionContextId": scope.world.context_id,
            });
            let resolved = scope.world.session.call("DOM.resolveNode", params).await?;
            let Some(id) = resolved["object"]["objectId"].as_str() else {
                return Ok(None);
            };
            let element = scope.holding(id);
            let multiple = element.ask("isMultiple", Vec::new()).await? == true;
            Ok::<_, Failure>(Some((element, multiple)))
        };
        // The document can be gone meanwhile, and the picker with it.
        let Ok(Some((element, multiple))) = opened.await else {
            return;
        };
        let listener = lock(&self.file_chooser_listener).clone();
        if let Some(listener) = listener {
            listener(Arc::new(FileChooserHandle {
                page: Arc::downgrade(&self),
                element: Arc::new(element),
                multiple,
            }));
        }
    }
}
