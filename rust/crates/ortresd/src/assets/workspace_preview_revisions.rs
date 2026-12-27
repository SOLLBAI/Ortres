#![allow(dead_code)]
//! Port of `apps/server/src/assets/WorkspacePreviewRevisions.ts`.

use std::sync::{Arc, Mutex, MutexGuard};

use futures::stream::{self, StreamExt};
use tokio::sync::Semaphore;

use super::media_file::read_file_revision;
use crate::workspace_paths::path_join;

const MAX_TRACKED_DOCUMENTS: usize = 64;
/// `MAX_TRACKED_FILES_PER_DOCUMENT`.
pub const MAX_TRACKED_FILES_PER_DOCUMENT: usize = 256;
const REVISION_READ_CONCURRENCY: usize = 8;

/// One opened HTML page: the canonical workspace root and the page's path below it.
/// `PreviewDocument`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewDocument {
    pub workspace_root: String,
    pub entry_relative_path: String,
}

/// `DocumentState`. `files` keeps insertion order like the TS `Map`; a missing file is recorded
/// as `None` (`null`).
struct DocumentState {
    version: u64,
    /// The page loads more files than are tracked, so no revision can speak for it.
    overflowed: bool,
    /// What each file the page asked for looked like when last compared; `None` while missing.
    files: Vec<(String, Option<String>)>,
    /// Reads are recorded one batch at a time, so an older read never overwrites a newer one.
    comparing: Arc<Semaphore>,
}

struct Inner {
    /// Insertion order is recency: the least recently minted document is dropped first.
    documents: Vec<(String, Arc<Mutex<DocumentState>>)>,
    /// One counter for all documents, so a document tracked again never repeats a revision.
    versions: u64,
}

/// `WorkspacePreviewRevisions`: tells an unchanged HTML preview from an edited one. A page's
/// revision covers the page and the files it has requested, and no other file: an edit elsewhere,
/// even next to it, leaves it alone. The TS `Context.Service` tag is
/// `ortres/assets/WorkspacePreviewRevisions`.
pub struct WorkspacePreviewRevisions {
    /// Tracked files are forgotten on restart, so revisions from an earlier process must not match.
    process_id: String,
    inner: Mutex<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn document_key(document: &PreviewDocument) -> String {
    serde_json::to_string(&[
        document.workspace_root.as_str(),
        document.entry_relative_path.as_str(),
    ])
    .unwrap_or_default()
}

fn join_workspace_path(document: &PreviewDocument, relative_path: &str) -> String {
    // Unlike `Path::join`, this keeps a name the page made absolute below the root.
    path_join(&document.workspace_root, relative_path)
}

impl WorkspacePreviewRevisions {
    fn record(
        &self,
        state: &Arc<Mutex<DocumentState>>,
        relative_path: &str,
        revision: Option<String>,
    ) {
        let mut inner = lock(&self.inner);
        let mut document = lock(state);
        match document
            .files
            .iter()
            .position(|(path, _)| path == relative_path)
        {
            None => {
                if document.files.len() >= MAX_TRACKED_FILES_PER_DOCUMENT {
                    document.overflowed = true;
                } else {
                    document.files.push((relative_path.to_string(), revision));
                }
            }
            Some(index) => {
                if document.files[index].1 == revision {
                    return;
                }
                document.files[index].1 = revision;
                inner.versions += 1;
                document.version = inner.versions;
            }
        }
    }

    /// `revision`: `None` when the page cannot be tracked; the client then reloads on workspace
    /// changes.
    pub async fn revision(&self, document: &PreviewDocument) -> Option<String> {
        let key = document_key(document);
        let state = {
            let mut inner = lock(&self.inner);
            let existing = inner
                .documents
                .iter()
                .position(|(candidate, _)| *candidate == key);
            let state = match existing {
                Some(index) => inner.documents.remove(index).1,
                None => {
                    inner.versions += 1;
                    let version = inner.versions;
                    Arc::new(Mutex::new(DocumentState {
                        version,
                        overflowed: false,
                        files: Vec::new(),
                        comparing: Arc::new(Semaphore::new(1)),
                    }))
                }
            };
            inner.documents.push((key, Arc::clone(&state)));
            if inner.documents.len() > MAX_TRACKED_DOCUMENTS {
                inner.documents.remove(0);
            }
            state
        };
        let comparing = lock(&state).comparing.clone();
        let _permit = comparing.acquire().await.ok();
        let mut relative_paths: Vec<String> = vec![document.entry_relative_path.clone()];
        for (path, _) in &lock(&state).files {
            if !relative_paths.contains(path) {
                relative_paths.push(path.clone());
            }
        }
        let file_paths: Vec<String> = relative_paths
            .iter()
            .map(|relative_path| join_workspace_path(document, relative_path))
            .collect();
        let revisions: Vec<Option<String>> = stream::iter(
            // Owned paths: a borrowing closure leaves this future unprovably `Send`.
            file_paths
                .into_iter()
                .map(|file_path| async move { read_file_revision(&file_path).await }),
        )
        .buffered(REVISION_READ_CONCURRENCY)
        .collect()
        .await;
        for (index, relative_path) in relative_paths.iter().enumerate() {
            let revision = revisions.get(index).cloned().flatten();
            self.record(&state, relative_path, revision);
        }
        let document = lock(&state);
        if document.overflowed {
            None
        } else {
            Some(format!("{}:{}", self.process_id, document.version))
        }
    }

    /// Whether this process handed out a revision of the page, and so holds what it loaded.
    pub fn tracks(&self, document: &PreviewDocument) -> bool {
        let key = document_key(document);
        let inner = lock(&self.inner);
        inner
            .documents
            .iter()
            .any(|(candidate, _)| *candidate == key)
    }

    /// `observe`: records a file the page requested, found or not, as part of the page.
    pub async fn observe(&self, document: &PreviewDocument, relative_path: &str) {
        // A document nobody minted here gets a new revision on its next mint, which reloads it.
        let key = document_key(document);
        let state = {
            let inner = lock(&self.inner);
            inner
                .documents
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, state)| Arc::clone(state))
        };
        let Some(state) = state else {
            return;
        };
        let comparing = lock(&state).comparing.clone();
        let _permit = comparing.acquire().await.ok();
        let file_path = join_workspace_path(document, relative_path);
        let revision = read_file_revision(&file_path).await;
        self.record(&state, relative_path, revision);
    }
}

fn with_process_id(process_id: String) -> WorkspacePreviewRevisions {
    WorkspacePreviewRevisions {
        process_id,
        inner: Mutex::new(Inner {
            documents: Vec::new(),
            versions: 0,
        }),
    }
}

/// `make`.
pub fn make() -> WorkspacePreviewRevisions {
    with_process_id(uuid::Uuid::new_v4().to_string())
}

/// `layer`.
pub fn layer() -> WorkspacePreviewRevisions {
    make()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;

    use pretty_assertions::assert_eq;

    use super::*;

    fn document(root: &str, entry: &str) -> PreviewDocument {
        PreviewDocument {
            workspace_root: root.to_string(),
            entry_relative_path: entry.to_string(),
        }
    }

    /// A deterministic process id lets the tests assert full revision strings.
    fn deterministic() -> WorkspacePreviewRevisions {
        with_process_id("process".to_string())
    }

    fn version_of(revision: &Option<String>) -> u64 {
        revision
            .as_deref()
            .and_then(|value| value.rsplit_once(':'))
            .and_then(|(_, version)| version.parse::<u64>().ok())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn revision_is_stable_while_the_entry_file_is_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_string_lossy().into_owned();
        fs::write(directory.path().join("index.html"), "<h1>One</h1>").unwrap();
        let revisions = deterministic();
        let page = document(&root, "index.html");

        let first = revisions.revision(&page).await;
        assert_eq!(first.as_deref(), Some("process:1"));
        assert_eq!(revisions.revision(&page).await, first);
    }

    #[tokio::test]
    async fn revision_changes_only_when_a_tracked_file_changes() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_string_lossy().into_owned();
        fs::write(directory.path().join("index.html"), "<h1>One</h1>").unwrap();
        fs::write(directory.path().join("app.js"), "one").unwrap();
        fs::write(directory.path().join("other.css"), "a").unwrap();
        let revisions = deterministic();
        let page = document(&root, "index.html");

        assert_eq!(version_of(&revisions.revision(&page).await), 1);
        // A newly observed file is tracked without minting a new revision.
        revisions.observe(&page, "app.js").await;
        assert_eq!(version_of(&revisions.revision(&page).await), 1);
        // Edits to files the page never requested leave its revision alone.
        fs::write(directory.path().join("other.css"), "changed and longer").unwrap();
        assert_eq!(version_of(&revisions.revision(&page).await), 1);
        // An edit to a requested file mints the next revision.
        fs::write(directory.path().join("app.js"), "one plus more").unwrap();
        let changed = revisions.revision(&page).await;
        assert_eq!(version_of(&changed), 2);
        assert_eq!(changed.as_deref(), Some("process:2"));
    }

    #[tokio::test]
    async fn observe_of_an_unknown_document_does_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_string_lossy().into_owned();
        fs::write(directory.path().join("index.html"), "page").unwrap();
        let revisions = deterministic();
        let page = document(&root, "index.html");
        let stranger = document(&root, "other.html");

        revisions.observe(&stranger, "index.html").await;
        // The stranger was not minted by observe, so its first revision is the process's first.
        assert_eq!(
            revisions.revision(&stranger).await.as_deref(),
            Some("process:1")
        );
        assert_eq!(
            revisions.revision(&page).await.as_deref(),
            Some("process:2")
        );
    }

    #[tokio::test]
    async fn observ_changed_tracked_file_bumps_version_and_missing_file_records_null() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_string_lossy().into_owned();
        fs::write(directory.path().join("index.html"), "page").unwrap();
        fs::write(directory.path().join("app.js"), "one").unwrap();
        let revisions = deterministic();
        let page = document(&root, "index.html");

        assert_eq!(version_of(&revisions.revision(&page).await), 1);
        revisions.observe(&page, "app.js").await;
        fs::write(directory.path().join("app.js"), "one changed").unwrap();
        revisions.observe(&page, "app.js").await;
        assert_eq!(version_of(&revisions.revision(&page).await), 2);

        fs::remove_file(directory.path().join("index.html")).unwrap();
        assert_eq!(version_of(&revisions.revision(&page).await), 3);
        // Still missing on the next read records the same null again, so no new revision.
        assert_eq!(version_of(&revisions.revision(&page).await), 3);
    }

    #[tokio::test]
    async fn documents_are_keyed_by_root_and_entry_and_share_one_version_counter() {
        let revisions = deterministic();
        let page_a = document("/missing-root", "index.html");
        let page_b = document("/missing-root", "other.html");
        let page_c = document("/other-root", "index.html");

        assert_eq!(
            revisions.revision(&page_a).await.as_deref(),
            Some("process:1")
        );
        assert_eq!(
            revisions.revision(&page_b).await.as_deref(),
            Some("process:2")
        );
        assert_eq!(
            revisions.revision(&page_c).await.as_deref(),
            Some("process:3")
        );
        assert_eq!(
            revisions.revision(&page_a).await.as_deref(),
            Some("process:1")
        );
    }

    #[tokio::test]
    async fn each_layer_gets_its_own_process_id() {
        let first = layer();
        let second = layer();
        let page = document("/missing-root", "index.html");
        let first_revision = first.revision(&page).await.unwrap();
        let second_revision = second.revision(&page).await.unwrap();
        assert_eq!(first_revision.rsplit_once(':').map(|(_, v)| v), Some("1"));
        assert_eq!(second_revision.rsplit_once(':').map(|(_, v)| v), Some("1"));
        let first_process = first_revision.rsplit_once(':').unwrap().0;
        let second_process = second_revision.rsplit_once(':').unwrap().0;
        assert!(uuid::Uuid::parse_str(first_process).is_ok());
        assert_ne!(first_process, second_process);
    }

    #[tokio::test]
    async fn tracking_more_than_256_files_marks_the_document_overflowed() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_string_lossy().into_owned();
        fs::write(directory.path().join("index.html"), "page").unwrap();
        let revisions = deterministic();
        let page = document(&root, "index.html");

        // The entry file is the first tracked file; 255 observed paths fill the 256 slots.
        assert_eq!(version_of(&revisions.revision(&page).await), 1);
        for index in 0..(MAX_TRACKED_FILES_PER_DOCUMENT - 1) {
            revisions
                .observe(&page, &format!("missing-{index}.js"))
                .await;
        }
        let full = revisions.revision(&page).await;
        assert_eq!(full.as_deref(), Some("process:1"));

        revisions.observe(&page, "one-too-many.js").await;
        assert_eq!(revisions.revision(&page).await, None);
        // Once overflowed, the document never becomes trackable again.
        revisions.observe(&page, "index.html").await;
        assert_eq!(revisions.revision(&page).await, None);
    }

    #[tokio::test]
    async fn keeps_only_the_64_most_recently_minted_documents() {
        let revisions = deterministic();
        let documents: Vec<PreviewDocument> = (0..MAX_TRACKED_DOCUMENTS)
            .map(|index| document("/missing-root", &format!("doc-{index}.html")))
            .collect();
        for (index, page) in documents.iter().enumerate() {
            let expected = format!("process:{}", index + 1);
            assert_eq!(
                revisions.revision(page).await.as_deref(),
                Some(expected.as_str())
            );
        }
        // Touching the oldest document makes the second oldest the one to evict.
        assert_eq!(
            revisions.revision(&documents[0]).await.as_deref(),
            Some("process:1")
        );
        let extra = document("/missing-root", "doc-extra.html");
        assert_eq!(
            revisions.revision(&extra).await.as_deref(),
            Some("process:65")
        );
        // The evicted document is minted fresh with a new version.
        assert_eq!(
            revisions.revision(&documents[1]).await.as_deref(),
            Some("process:66")
        );
        assert_eq!(
            revisions.revision(&documents[0]).await.as_deref(),
            Some("process:1")
        );
        // Re-minting doc-1 pushed the now oldest surviving document (doc-2) out.
        assert_eq!(
            revisions.revision(&documents[2]).await.as_deref(),
            Some("process:67")
        );
        // The other surviving documents keep their versions (doc-4 is the oldest among them).
        assert_eq!(
            revisions.revision(&documents[4]).await.as_deref(),
            Some("process:5")
        );
    }

    #[test]
    fn tracked_constants_match_the_ts() {
        assert_eq!(MAX_TRACKED_DOCUMENTS, 64);
        assert_eq!(MAX_TRACKED_FILES_PER_DOCUMENT, 256);
        assert_eq!(REVISION_READ_CONCURRENCY, 8);
    }
}
