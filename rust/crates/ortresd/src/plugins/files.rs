//! The folders of plugins on disk. Nothing here reads a file outside the folder of its plugin.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use super::manifest::{Manifest, validate_plugin_manifest};
use crate::list_entries::node_fs_error;

#[cfg(windows)]
pub use std::os::windows::fs::{symlink_dir as link_folder, symlink_file as link_file};

#[cfg(unix)]
pub use std::os::unix::fs::{symlink as link_folder, symlink as link_file};

const MIME_TYPES: [(&str, &str); 14] = [
    ("html", "text/html; charset=utf-8"),
    ("htm", "text/html; charset=utf-8"),
    ("js", "application/javascript; charset=utf-8"),
    ("mjs", "application/javascript; charset=utf-8"),
    ("css", "text/css; charset=utf-8"),
    ("json", "application/json; charset=utf-8"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("ico", "image/x-icon"),
    ("woff2", "font/woff2"),
    ("txt", "text/plain; charset=utf-8"),
];

#[derive(Debug, PartialEq, Eq)]
pub struct Asset {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

/// A folder in the plugins folder that has a `plugin.json`.
pub struct Found {
    pub folder: String,
    pub root: PathBuf,
    pub is_symlink: bool,
    pub manifest: Result<Manifest, String>,
}

/// As libuv words it.
pub fn failure(error: &io::Error, syscall: &str, path: &Path) -> String {
    let error = node_fs_error(error, syscall, &path.to_string_lossy());
    error["message"].as_str().unwrap_or_default().to_owned()
}

/// `root` is canonical. The file that `path` leads to, only when that is in `root` too.
fn file_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let real = fs::canonicalize(path).ok()?;
    (real.starts_with(root) && fs::metadata(&real).ok()?.is_file()).then_some(real)
}

fn read_json(root: &Path) -> Option<Value> {
    let root = fs::canonicalize(root).ok()?;
    let bytes = fs::read(file_inside(&root, &root.join("plugin.json"))?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The manifest of the plugin that was just put in `root`.
pub fn read_installed(root: &Path, id: &str) -> Result<Manifest, String> {
    let file = root.join("plugin.json");
    fs::metadata(&file).map_err(|error| failure(&error, "open", &file))?;
    let raw = read_json(root)
        .ok_or_else(|| format!("{} is not a JSON file of the plugin.", file.display()))?;
    validate_plugin_manifest(&raw, id)
}

pub fn find_plugins(plugins_dir: &Path) -> Vec<Found> {
    let entries = fs::read_dir(plugins_dir).into_iter().flatten().flatten();
    let found = entries.filter_map(|entry| {
        let folder = entry.file_name().to_string_lossy().into_owned();
        let root = entry.path();
        if folder.starts_with('.') || !fs::metadata(&root).ok()?.is_dir() {
            return None;
        }
        let is_symlink = fs::symlink_metadata(&root).ok()?.is_symlink();
        let manifest = validate_plugin_manifest(&read_json(&root)?, &folder);
        Some(Found {
            folder,
            root,
            is_symlink,
            manifest,
        })
    });
    found.collect()
}

/// `path` is as the address has it, still encoded: like Node, this never decodes it.
fn path_inside(root: &Path, path: &str) -> Option<PathBuf> {
    let mut names = Vec::new();
    for name in path.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                names.pop()?;
            }
            _ => {
                let mut parts = Path::new(name).components();
                let is_plain = matches!(
                    (parts.next(), parts.next()),
                    (Some(Component::Normal(part)), None) if part == name
                );
                // On Windows a colon names a drive or another stream of a file.
                if !is_plain || (cfg!(windows) && name.contains(':')) {
                    return None;
                }
                names.push(name);
            }
        }
    }
    Some(
        names
            .iter()
            .fold(root.to_owned(), |path, name| path.join(name)),
    )
}

pub fn read_asset(root: &Path, path: &str) -> Option<Asset> {
    let root = fs::canonicalize(root).ok()?;
    let path = path.trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let path = path_inside(&root, path)?;
    let bytes = fs::read(file_inside(&root, &path)?).ok()?;
    let extension = path.extension().unwrap_or_default();
    let extension = extension.to_string_lossy().to_lowercase();
    let known = MIME_TYPES.iter().find(|(known, _)| *known == extension);
    Some(Asset {
        bytes,
        content_type: known.map_or("application/octet-stream", |(_, kind)| *kind),
    })
}

/// `plugins` of `plugins-state.json`.
pub fn read_state(path: &Path) -> Map<String, Value> {
    let state = fs::read(path).ok();
    let state = state.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    match state.and_then(|mut state| state.get_mut("plugins").map(Value::take)) {
        Some(Value::Object(plugins)) => plugins,
        _ => Map::new(),
    }
}

pub fn write_state(path: &Path, plugins: Map<String, Value>) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut state = Map::new();
    state.insert("plugins".to_owned(), Value::Object(plugins));
    let text = serde_json::to_string_pretty(&state)?;
    fs::write(path, format!("{text}\n"))
}

/// `fs.cp` with `recursive`: a link stays a link, to the same place.
pub fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(from).map_err(|error| failure(&error, "lstat", from))?;
    if metadata.is_dir()
        && let Some(real_from) = fs::canonicalize(from).ok()
        && let Some(folder) = to.parent().and_then(|folder| fs::canonicalize(folder).ok())
        && folder.starts_with(&real_from)
    {
        let (from, to) = (from.display(), to.display());
        return Err(format!(
            "Cannot copy '{from}' to a subdirectory of self '{to}'"
        ));
    }
    copy_entry(from, to).map_err(|error| {
        let (from, to) = (from.display(), to.display());
        format!("Cannot copy '{from}' to '{to}': {error}")
    })
}

fn copy_entry(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_symlink() {
        let target = fs::read_link(from)?;
        let target = match from.parent() {
            Some(folder) => folder.join(target),
            None => target,
        };
        return if fs::metadata(from).is_ok_and(|it| it.is_dir()) {
            link_folder(&target, to)
        } else {
            link_file(&target, to)
        };
    }
    if metadata.is_file() {
        return fs::copy(from, to).map(|_| ());
    }
    if !metadata.is_dir() {
        return Err(io::Error::other("it is not a file, a folder or a link"));
    }
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy_entry(&entry.path(), &to.join(entry.file_name()))?;
    }
    #[cfg(unix)]
    fs::set_permissions(to, metadata.permissions())?;
    Ok(())
}

/// `rename`, which fails instead of replacing what is at `to`.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
            // A file system that cannot do it in one step.
            Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => {}
            done => return done.map_err(io::Error::from),
        }
    }
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(error) => Err(error),
    }
}

/// `fs.rm` with `recursive` and `force`. Of a link only the link goes.
pub fn remove(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else if cfg!(windows) && metadata.is_symlink() {
        // Windows keeps links to folders apart from links to files.
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    } else {
        fs::remove_file(path)
    }
}
