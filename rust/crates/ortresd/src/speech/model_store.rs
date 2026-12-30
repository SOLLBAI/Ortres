//! `apps/server/src/speech/SpeechModelStore.ts`: the files of the models, in the state folder.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use futures::StreamExt as _;
use ortres_paths::expand_home_path;
use ortres_shared::js_text::js_trim;
use sha2::{Digest as _, Sha256};
use tokio::time::timeout;

use super::model::ModelFile;
use crate::fetch_client;

const HOST: &str = "https://huggingface.co";
const DOWNLOAD_ATTEMPTS: usize = 3;
/// `bodyTimeout` of Node's `fetch`: between two pieces of an answer.
const BODY_TIMEOUT: Duration = Duration::from_secs(300);
const LINK_SEARCH_DEPTH: usize = 5;
const LINK_SEARCH_ENTRIES: usize = 5_000;

/// How far a download is, for who asks meanwhile.
#[derive(Debug, Default)]
pub struct Progress {
    pub downloaded: AtomicU64,
    pub verifying: AtomicBool,
}

impl Progress {
    fn at(&self, downloaded: u64) {
        self.downloaded.store(downloaded, Ordering::Relaxed);
        self.verifying.store(false, Ordering::Relaxed);
    }

    fn verify(&self) {
        self.verifying.store(true, Ordering::Relaxed);
    }
}

enum Failure {
    /// What was sent is not the model. Another attempt would get the same.
    Refused(String),
    /// The connection or the disk. The next attempt goes on where this one ended.
    Interrupted(String),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Interrupted(error.to_string())
    }
}

fn refused(reason: impl std::fmt::Display) -> Failure {
    Failure::Refused(format!("Speech model download failed: {reason}."))
}

pub struct ModelStore {
    directory: PathBuf,
    home: String,
    host: String,
    /// Files whose digest failed, by identity, so that a status does not call them ready.
    corrupt: Mutex<HashMap<PathBuf, String>>,
}

/// A download in work, removed unless it became the model.
struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// `<model>.gguf.<uuid>.part`.
fn is_partial(name: &str) -> bool {
    let parts = name
        .strip_suffix(".part")
        .and_then(|name| name.rsplit_once('.'));
    parts.is_some_and(|(model, id)| {
        let id = (id.len() == 36)
            .then(|| uuid::Uuid::parse_str(id).ok())
            .flatten();
        model.ends_with(".gguf") && id.is_some_and(|id| id.get_version_num() == 4)
    })
}

fn beside(file: &Path, ending: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

fn remove_if_there(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// For this user only.
fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

fn write_private(file: &Path, text: &str) {
    let mut options = OpenOptions::new();
    let options = options.write(true).create(true).truncate(true);
    let written = private(options)
        .open(file)
        .and_then(|mut file| file.write_all(text.as_bytes()));
    if let Err(error) = written {
        tracing::debug!(%error, "could not write beside a speech model");
    }
}

#[cfg(unix)]
fn device_and_inode(_: &Path, info: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    Some((info.dev(), info.ino()))
}

#[cfg(windows)]
fn device_and_inode(file: &Path, _: &fs::Metadata) -> Option<(u64, u64)> {
    let identity = winapi_util::file::information(File::open(file).ok()?).ok()?;
    Some((identity.volume_serial_number(), identity.file_index()))
}

/// Which file is at `file`, if it is one of the model's size.
fn identity(model: &ModelFile, file: &Path) -> Option<String> {
    let info = fs::metadata(file).ok()?;
    if !info.is_file() || info.len() != model.size {
        return None;
    }
    let modified = info.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let (device, inode) = device_and_inode(file, &info)?;
    Some(format!(
        "{}:{}:{}:{device}:{inode}",
        model.sha256,
        info.len(),
        modified.as_millis()
    ))
}

fn digest_matches(model: &ModelFile, file: &Path) -> bool {
    let digest = || -> io::Result<String> {
        let mut file = File::open(file)?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 256 * 1024];
        loop {
            match file.read(&mut buffer)? {
                0 => return Ok(hex::encode(hash.finalize())),
                read => hash.update(&buffer[..read]),
            }
        }
    };
    digest().is_ok_and(|digest| digest == model.sha256)
}

fn files_under(source: PathBuf) -> Vec<(PathBuf, u64)> {
    let mut files = Vec::new();
    let mut pending = vec![(source, LINK_SEARCH_DEPTH)];
    for _ in 0..LINK_SEARCH_ENTRIES {
        let Some((entry, depth)) = pending.pop() else {
            break;
        };
        let Ok(info) = fs::metadata(&entry) else {
            continue;
        };
        if info.is_file() {
            files.push((entry, info.len()));
        } else if info.is_dir()
            && depth > 0
            && let Ok(entries) = fs::read_dir(&entry)
        {
            let entries = entries.flatten();
            pending.extend(entries.map(|entry| (entry.path(), depth - 1)));
        }
    }
    files
}

#[cfg(unix)]
fn symlink(file: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(file, link)
}

#[cfg(windows)]
fn symlink(file: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(file, link)
}

/// Runs what reads whole files beside the tasks.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

impl ModelStore {
    /// No download is active before the store opens, so what one left is removed.
    pub fn open(state_dir: &Path, home: String) -> Self {
        Self::with_host(state_dir, home, HOST.to_owned())
    }

    pub(super) fn with_host(state_dir: &Path, home: String, host: String) -> Self {
        let directory = state_dir.join("speech").join("models");
        for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
            if entry.file_name().to_str().is_some_and(is_partial) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Self {
            directory,
            home,
            host,
            corrupt: Mutex::default(),
        }
    }

    fn path(&self, model: &ModelFile) -> PathBuf {
        self.directory.join(&model.filename)
    }

    fn is_corrupt(&self, file: &Path, identity: &str) -> bool {
        let corrupt = self.corrupt.lock().unwrap_or_else(PoisonError::into_inner);
        corrupt.get(file).is_some_and(|known| known == identity)
    }

    /// Checks only the size, never the whole file.
    pub fn is_ready(&self, model: &ModelFile) -> bool {
        let file = self.path(model);
        identity(model, &file).is_some_and(|identity| !self.is_corrupt(&file, &identity))
    }

    /// The outside file that a linked model points at.
    pub fn linked_from(&self, model: &ModelFile) -> Option<String> {
        let file = self.path(model);
        match fs::read_link(&file) {
            Ok(target) => Some(target.to_string_lossy().into_owned()),
            Err(_) => fs::read_to_string(beside(&file, ".source")).ok(),
        }
    }

    /// The installed file, once its digest was right. It is trusted while it stays the same file.
    pub async fn installed_path(self: &Arc<Self>, model: &ModelFile) -> Option<PathBuf> {
        let (store, model) = (Arc::clone(self), model.clone());
        blocking(move || store.verified(&model, None)).await?
    }

    fn verified(&self, model: &ModelFile, progress: Option<&Progress>) -> Option<PathBuf> {
        let file = self.path(model);
        let found = identity(model, &file)?;
        if self.is_corrupt(&file, &found) {
            return None;
        }
        let record = beside(&file, ".verified");
        if fs::read_to_string(&record).is_ok_and(|recorded| recorded == found) {
            return Some(file);
        }
        if let Some(progress) = progress {
            progress.verify();
        }
        if !digest_matches(model, &file) {
            let mut corrupt = self.corrupt.lock().unwrap_or_else(PoisonError::into_inner);
            corrupt.insert(file, found);
            return None;
        }
        if identity(model, &file).as_ref() != Some(&found) {
            return None;
        }
        write_private(&record, &found);
        Some(file)
    }

    /// Where the Hugging Face cache and Handy keep the same file.
    fn known_copies(&self, model: &ModelFile) -> Vec<PathBuf> {
        let home = Path::new(&self.home);
        let snapshot = home
            .join(".cache/huggingface/hub")
            .join(format!("models--{}", model.id.replacen('/', "--", 1)))
            .join("snapshots")
            .join(&model.revision)
            .join(&model.filename);
        let app_data: &[&str] = if cfg!(target_os = "macos") {
            &["Library/Application Support"]
        } else if cfg!(windows) {
            &["AppData/Roaming"]
        } else {
            &[".local/share", ".config"]
        };
        let of_handy = app_data.iter().map(|folder| {
            let folder = home.join(folder).join("com.pais.handy/models");
            folder.join(&model.filename)
        });
        std::iter::once(snapshot).chain(of_handy).collect()
    }

    /// Installs those of `models` that are at `source`, a file or a folder, as links and never as
    /// copies. Returns their ids.
    pub async fn link(
        self: &Arc<Self>,
        models: Vec<ModelFile>,
        source: String,
    ) -> Result<Vec<String>, String> {
        let store = Arc::clone(self);
        let linked = blocking(move || -> io::Result<_> {
            let source = expand_home_path(js_trim(&source), &store.home);
            store.link_from(&models, &std::path::absolute(source)?)
        });
        let linked = linked.await.ok_or("the search ended early")?;
        linked.map_err(|error| error.to_string())
    }

    fn link_from(&self, models: &[ModelFile], source: &Path) -> io::Result<Vec<String>> {
        fs::create_dir_all(&self.directory)?;
        let mut linked: Vec<String> = Vec::new();
        for (file, size) in files_under(source.to_owned()) {
            for model in models {
                if model.size != size || linked.contains(&model.id) {
                    continue;
                }
                if self.link_one(model, &file)? {
                    linked.push(model.id.clone());
                }
            }
        }
        Ok(linked)
    }

    fn link_one(&self, model: &ModelFile, file: &Path) -> io::Result<bool> {
        let installed = self.path(model);
        // Pointing at Ortres's own folder must not replace a file with a link to itself.
        if fs::canonicalize(file).ok() == fs::canonicalize(&installed).ok()
            || self.verified(model, None).is_some()
        {
            return Ok(false);
        }
        let Some(found) = identity(model, file) else {
            return Ok(false);
        };
        if !digest_matches(model, file) {
            return Ok(false);
        }
        // Renamed once it is whole, so that a link that fails removes nothing.
        let staged = Partial(self.partial(model));
        // Windows lets few accounts make symbolic links. A hard link shares the bytes too.
        let is_hard = symlink(file, &staged.0).is_err();
        if is_hard {
            fs::hard_link(file, &staged.0)?;
        }
        if identity(model, &staged.0).as_ref() != Some(&found) {
            return Ok(false);
        }
        fs::rename(&staged.0, &installed)?;
        // A hard link does not say where it came from.
        let source = beside(&installed, ".source");
        if is_hard {
            write_private(&source, &file.to_string_lossy());
        } else {
            let _ = remove_if_there(&source);
        }
        write_private(&beside(&installed, ".verified"), &found);
        Ok(true)
    }

    fn partial(&self, model: &ModelFile) -> PathBuf {
        let id = uuid::Uuid::new_v4();
        beside(&self.path(model), &format!(".{id}.part"))
    }

    /// Links a copy that another program has here, and downloads only without one. What was
    /// downloaded is removed when this is dropped before its end.
    pub async fn download(
        self: &Arc<Self>,
        model: &ModelFile,
        progress: &Arc<Progress>,
    ) -> Result<PathBuf, String> {
        let there = {
            let (store, model, progress) = (Arc::clone(self), model.clone(), Arc::clone(progress));
            blocking(move || -> io::Result<_> {
                fs::create_dir_all(&store.directory)?;
                if let Some(file) = store.verified(&model, Some(&progress)) {
                    return Ok(Some(file));
                }
                let models = std::slice::from_ref(&model);
                let copies = store.known_copies(&model);
                let is_linked = copies.iter().any(|copy| {
                    let linked = store.link_from(models, copy);
                    linked.is_ok_and(|linked| !linked.is_empty())
                });
                Ok(is_linked.then(|| store.path(&model)))
            })
        };
        let there = there.await.ok_or("the check of the file ended early")?;
        if let Some(file) = there.map_err(|error| error.to_string())? {
            return Ok(file);
        }
        let partial = Partial(self.partial(model));
        for attempt in 1..=DOWNLOAD_ATTEMPTS {
            let offset = fs::metadata(&partial.0).map_or(0, |info| info.len());
            if offset == model.size {
                break;
            }
            match self.fetch(model, &partial.0, offset, progress).await {
                Ok(()) => {}
                Err(Failure::Interrupted(_)) if attempt < DOWNLOAD_ATTEMPTS => {}
                Err(Failure::Refused(error) | Failure::Interrupted(error)) => return Err(error),
            }
        }
        progress.verify();
        let (store, model) = (Arc::clone(self), model.clone());
        let installed = blocking(move || -> Result<_, Failure> {
            if identity(&model, &partial.0).is_none() || !digest_matches(&model, &partial.0) {
                return Err(refused("verification"));
            }
            let file = store.path(&model);
            fs::rename(&partial.0, &file)?;
            let _ = remove_if_there(&beside(&file, ".source"));
            if let Some(identity) = identity(&model, &file) {
                write_private(&beside(&file, ".verified"), &identity);
            }
            Ok(file)
        });
        let installed = installed.await.ok_or("the check of the file ended early")?;
        installed.map_err(|(Failure::Refused(error) | Failure::Interrupted(error))| error)
    }

    async fn fetch(
        &self,
        model: &ModelFile,
        partial: &Path,
        offset: u64,
        progress: &Progress,
    ) -> Result<(), Failure> {
        let ModelFile {
            id,
            revision,
            filename,
            size,
            ..
        } = model;
        let url = format!("{}/{id}/resolve/{revision}/{filename}", self.host);
        let range = (offset > 0).then(|| format!("bytes={offset}-"));
        let answer = fetch_client::download(&url, range.as_deref()).await;
        let answer = answer.map_err(Failure::Interrupted)?;
        let status = answer.status().as_u16();
        let is_resumed = offset > 0 && status == 206;
        if !is_resumed && status != 200 {
            return Err(refused(format!("status {status}")));
        }
        let header = |name: &str| answer.headers().get(name)?.to_str().ok();
        if is_resumed {
            let expected = format!("bytes {offset}-{}/{size}", size - 1);
            if header("content-range") != Some(&expected) {
                return Err(refused("range"));
            }
        }
        let mut downloaded = if is_resumed { offset } else { 0 };
        let length = header("content-length").and_then(|length| length.parse::<u64>().ok());
        if length.is_some_and(|length| length != size - downloaded) {
            return Err(refused("size"));
        }
        progress.at(downloaded);
        let mut options = OpenOptions::new();
        let options = options.create(true).append(is_resumed);
        let options = options.write(true).truncate(!is_resumed);
        let mut file = private(options).open(partial)?;
        let mut body = answer.bytes_stream();
        loop {
            let piece = timeout(BODY_TIMEOUT, body.next()).await;
            let piece = piece.map_err(|_| Failure::Interrupted("Body Timeout Error".to_owned()))?;
            let Some(piece) = piece else {
                return Ok(());
            };
            let piece =
                piece.map_err(|error| Failure::Interrupted(error.without_url().to_string()))?;
            downloaded += piece.len() as u64;
            if downloaded > *size {
                return Err(refused("size"));
            }
            file.write_all(&piece)?;
            progress.at(downloaded);
        }
    }

    /// Removes Ortres's file or link. What a link points at stays.
    pub fn remove(&self, model: &ModelFile) -> io::Result<()> {
        let file = self.path(model);
        remove_if_there(&file)?;
        remove_if_there(&beside(&file, ".verified"))?;
        remove_if_there(&beside(&file, ".source"))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "model_store_tests.rs"]
pub(crate) mod tests;
