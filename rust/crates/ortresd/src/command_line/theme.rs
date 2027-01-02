//! Port of `apps/server/src/cli/theme.ts`. A server that runs watches these files, so its clients
//! follow a change without being asked.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use ortres_paths::expand_home_path;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_json;
use ortres_shared::js_text::js_trim;
use ortres_shared::theme_palettes::{BUILT_IN_THEME_IDS, UNPUBLISHABLE_THEME_IDS};
use serde_json::{Map, Value};

use super::Failure;
use super::home::{Home, Host};
use super::parse::Invocation;
use super::spec::{Argument, BASE_DIR, Check, Command, Flag, Kind, argument, command, flag, group};
use crate::environment_theme::{
    MAX_THEME_FILE_BYTES, decode_theme_file, has_colors, inode, is_environment_theme_id,
    read_published_themes, read_theme_file_guarded,
};
use crate::lenient_json::parse_lenient_json;
use crate::owned_tables::now_millis;
use crate::server_runtime_state::{is_process_alive, read_persisted_server_runtime_state};

const ID: Flag = flag(
    "id",
    Kind::Text,
    "Theme id to publish a file under, instead of its filename.",
);
const THEME: Argument = argument(
    "theme",
    Check::Any,
    "A theme id (a built-in, or one this machine publishes, where themes/nightfall.json is \"nightfall\"), or a path to a theme JSON file to publish and set in one step.",
);
const SET: Command = command(
    "set",
    "Set the environment's theme. The web app this server serves and the desktop app on this machine switch to it; a desktop app connected from another machine does not.",
    &[BASE_DIR, ID],
    &[THEME],
);
const CLEAR: Command = command(
    "clear",
    "Remove the environment's theme; clients keep what they have.",
    &[BASE_DIR],
    &[],
);
const SHOW: Command = command(
    "show",
    "Show the environment's theme and its published themes.",
    &[BASE_DIR],
    &[],
);
pub const COMMAND: Command = group(
    "theme",
    "Inspect and set environment-wide theme defaults.",
    &[SET, CLEAR, SHOW],
);

const DEFAULT_THEME: &str = "defaultTheme";
const DEFAULT_THEME_SET_AT: &str = "defaultThemeSetAt";
/// No lock keeps the server from writing the settings at the same time.
const CONCURRENT_WRITE_ATTEMPTS: usize = 5;
const INVALID_ID_REASON: &str =
    "is not a valid theme id (lowercase letters, digits, and hyphens; not an appearance keyword)";

pub fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    println!("{}", answer(invocation, host)?);
    Ok(())
}

/// What stdout shows, which ends with a line break of its own.
fn answer(invocation: &Invocation, host: &Host) -> Result<String, Failure> {
    let paths = || Paths::find(host, invocation.flag("base-dir"));
    match invocation.path[..] {
        ["theme", "set"] => set(invocation, host, write_default_theme),
        ["theme", "clear"] => {
            let settings = paths()?.settings;
            write_default_theme(&settings, None)?;
            Ok(format!(
                "Environment theme cleared in {}.\n",
                settings.display()
            ))
        }
        _ => show(&paths()?),
    }
}

struct Paths {
    settings: PathBuf,
    themes: PathBuf,
}

fn has_live_server(state_dir: &Path) -> bool {
    let state = read_persisted_server_runtime_state(&state_dir.join("server-runtime.json"));
    state.is_some_and(|state| is_process_alive(state.pid))
}

impl Paths {
    /// A dev server of Node with an implicit home keeps its state in `dev`. It is followed unless a
    /// `userdata` server is running too, the same order `t3 pair` checks.
    fn find(host: &Host, given: Option<&str>) -> Result<Self, Failure> {
        let variable = host.variable("ORTRES_HOME");
        let is_named = given.is_some() || variable.is_some_and(|home| !js_trim(home).is_empty());
        let home = Home::find(host, given)?;
        let dev = home.base_dir.join("dev");
        let is_dev = !is_named && !has_live_server(&home.state_dir) && has_live_server(&dev);
        let state_dir = if is_dev { dev } else { home.state_dir };
        Ok(Self {
            settings: state_dir.join("settings.json"),
            themes: state_dir.join("themes"),
        })
    }

    fn published(&self) -> Vec<String> {
        let themes = read_published_themes(&self.themes.to_string_lossy(), &mut || {});
        let mut ids: Vec<_> = themes.into_iter().map(|theme| theme.id).collect();
        ids.sort();
        ids
    }
}

fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

/// The text of the settings and what is in it. A file that cannot be read is never written over.
fn read_settings(path: &Path) -> Result<(String, Map<String, Value>), Failure> {
    let raw = match read_text(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(_) => {
            return Err(Failure::from(format!(
                "Could not read {}. Fix its permissions, then run this again.",
                path.display()
            )));
        }
    };
    if js_trim(&raw).is_empty() {
        return Ok((raw, Map::new()));
    }
    match parse_lenient_json(&raw) {
        Some(Value::Object(settings)) => Ok((raw, settings)),
        _ => Err(Failure::from(format!(
            "{} is not a JSON object. Fix or remove it, then run this again.",
            path.display()
        ))),
    }
}

/// Without a theme it takes the default away.
fn write_default_theme(path: &Path, theme_id: Option<&str>) -> Result<(), Failure> {
    let not_written = || Failure::from(format!("Could not write {}.", path.display()));
    for _ in 0..CONCURRENT_WRITE_ATTEMPTS {
        let (raw, mut settings) = read_settings(path)?;
        match theme_id {
            Some(theme_id) => {
                // The timestamp lets clients reapply the same theme.
                let now = crate::iso::format(now_millis() as f64).ok_or_else(not_written)?;
                settings.insert(DEFAULT_THEME.to_owned(), Value::from(theme_id));
                settings.insert(DEFAULT_THEME_SET_AT.to_owned(), Value::from(now));
            }
            None => settings.retain(|key, _| key != DEFAULT_THEME && key != DEFAULT_THEME_SET_AT),
        }
        let contents = js_json::stringify_pretty(&Value::Object(settings));
        let contents = contents.map_err(|_| not_written())?;
        if read_text(path).unwrap_or_default() != raw {
            continue;
        }
        return write_file_string_atomically(path, &format!("{contents}\n"))
            .map_err(|_| not_written());
    }
    Err(Failure::from(format!(
        "{} kept changing while writing (gave up after {CONCURRENT_WRITE_ATTEMPTS} attempts). Try again.",
        path.display()
    )))
}

fn show(paths: &Paths) -> Result<String, Failure> {
    let (_, settings) = read_settings(&paths.settings)?;
    let theme = settings.get(DEFAULT_THEME).and_then(Value::as_str);
    let theme = match theme.filter(|theme| !theme.is_empty()) {
        Some(theme) => format!("\"{theme}\""),
        None => "not set".to_owned(),
    };
    let published = paths.published();
    let published = if published.is_empty() {
        format!("none (publish into {})", paths.themes.display())
    } else {
        published.join(", ")
    };
    Ok(format!(
        "Environment theme: {theme}.\n\nPublished themes: {published}.\n"
    ))
}

/// `write` makes the theme the default. When it fails, what was published is undone.
fn set(
    invocation: &Invocation,
    host: &Host,
    write: impl FnOnce(&Path, Option<&str>) -> Result<(), Failure>,
) -> Result<String, Failure> {
    let given = invocation.argument(0);
    let expand = |path: &str| expand_home_path(path, &host.home_directory);
    let mut target = expand(js_trim(given));
    if target.is_empty() {
        let clear = super::service::command(invocation, host, "theme clear", &[]);
        return Err(Failure::from(format!(
            "Provide a theme id or file, or run `{clear}` to remove the theme."
        )));
    }
    let paths = Paths::find(host, invocation.flag("base-dir"))?;

    // A bare theme id must not publish a file of that name in the working directory.
    let looks_like_path =
        target.ends_with(".json") || target.contains(['/', '\\']) || target.starts_with('~');
    if !looks_like_path {
        check_known(&target, &paths)?;
        write(&paths.settings, Some(&target))?;
        return Ok(format!(
            "Environment theme set to \"{target}\" in {}.\n",
            paths.settings.display()
        ));
    }

    // Spaces stay part of the path when the argument names a file as typed. Win32 drops trailing
    // spaces from ordinary paths, so only leading ones can name another file there.
    let mut as_typed = expand(given);
    if cfg!(windows) && !as_typed.starts_with(r"\\?\") {
        as_typed.truncate(as_typed.trim_end_matches(' ').len());
    }
    if Path::new(&host.absolute(&as_typed)).is_file() {
        target = as_typed;
    }
    let source = PathBuf::from(host.absolute(&target));
    if !source.exists() {
        return Err(unreadable(&target));
    }
    read_settings(&paths.settings)?;
    let published = publish(&paths.themes, &source, &target, invocation.flag("id"))?;
    let theme_id = &published.theme_id;
    write(&paths.settings, Some(theme_id)).inspect_err(|_| published.revert())?;
    published.clean_up();
    Ok(format!(
        "Published {target} as \"{theme_id}\" and set it as the environment theme.\n"
    ))
}

fn check_known(theme_id: &str, paths: &Paths) -> Result<(), Failure> {
    if !is_environment_theme_id(theme_id) {
        return Err(Failure::from(format!(
            "\"{theme_id}\" {INVALID_ID_REASON}."
        )));
    }
    let mut known = paths.published();
    known.extend(BUILT_IN_THEME_IDS.map(str::to_owned));
    known.sort();
    if known.iter().any(|known| known == theme_id) {
        return Ok(());
    }
    Err(Failure::from(format!(
        "No theme named \"{theme_id}\". Available: {}. Publish one by passing a theme file instead of an id.",
        known.join(", ")
    )))
}

fn unreadable(shown: &str) -> Failure {
    Failure::from(format!("Could not read {shown}."))
}

/// The text of a theme file that can be published. `shown` names it in a refusal.
fn read_theme(source: &Path, shown: &str) -> Result<String, Failure> {
    let info = std::fs::metadata(source).map_err(|_| unreadable(shown))?;
    if !info.is_file() {
        return Err(unreadable(shown));
    }
    if info.len() > MAX_THEME_FILE_BYTES {
        return Err(Failure::from(format!(
            "{shown} is larger than {MAX_THEME_FILE_BYTES} bytes, which is more than a theme can publish."
        )));
    }
    // The guarded reader refuses a link, which the person may well pass.
    let resolved = std::fs::canonicalize(source).map_err(|_| unreadable(shown))?;
    let resolved = resolved.to_string_lossy();
    let raw = read_theme_file_guarded(&resolved, MAX_THEME_FILE_BYTES, &mut || {});
    let raw = raw.ok_or_else(|| unreadable(shown))?;
    let theme = decode_theme_file(&raw).ok_or_else(|| {
        format!(
            "{shown} is not a valid theme file. Use a theme exported from Ortres, or a seeded file with name, appearance, canvas, and accent."
        )
    })?;
    if !has_colors(&theme) {
        return Err(Failure::from(format!("{shown} has no colors to publish.")));
    }
    Ok(raw)
}

/// `path.basename(path, ".json")`.
fn name_of(source: &Path) -> String {
    let name = source.file_name().unwrap_or_default().to_string_lossy();
    let id = name.strip_suffix(".json").filter(|id| !id.is_empty());
    id.unwrap_or(&name).to_owned()
}

fn is_directory(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(info) => Ok(info.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Fails when something is at `path`, so a link that was left there is never followed.
fn create(path: &Path, mode: u32) -> std::io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    options.open(path)
}

/// Which file is at `path`, link or not.
fn file_id(path: &Path) -> Option<u64> {
    inode(path, &std::fs::symlink_metadata(path).ok()?)
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// A theme file that is in its place, and what it takes to undo that.
struct Published {
    theme_id: String,
    destination: PathBuf,
    /// Which file this process put there.
    ours: u64,
    /// The theme that was there before.
    backup: Option<PathBuf>,
}

impl Published {
    /// Only replaces the file of this process or nothing: one that was published since then stays.
    fn revert(&self) {
        let is_gone = std::fs::symlink_metadata(&self.destination).is_err();
        let found = file_id(&self.destination);
        let is_ours = found == Some(self.ours);
        // There is nobody to tell of a failure but the one who gets the first.
        let _ = match &self.backup {
            Some(backup) if is_gone || is_ours => std::fs::rename(backup, &self.destination),
            Some(backup) if found.is_some() => std::fs::remove_file(backup),
            None if is_ours => std::fs::remove_file(&self.destination),
            _ => Ok(()),
        };
    }

    fn clean_up(&self) {
        if let Some(backup) = &self.backup {
            let _ = std::fs::remove_file(backup);
        }
    }
}

enum NotSaved {
    Directory,
    Failed,
}

/// Moves the theme at `destination` out of the way. `None` when there is none.
fn save_previous(destination: &Path) -> Result<Option<PathBuf>, NotSaved> {
    // A fresh name leaves the backup of a publish that crashed as it is.
    let backup = beside(destination, &format!(".rollback-{}", random_uuid_v4()));
    // A rename onto a file refuses a directory, also one that was made since the check.
    drop(create(&backup, 0o600).map_err(|_| NotSaved::Failed)?);
    let Err(error) = std::fs::rename(destination, &backup) else {
        return Ok(Some(backup));
    };
    let _ = std::fs::remove_file(&backup);
    if error.kind() == ErrorKind::NotFound {
        Ok(None)
    } else if is_directory(destination).unwrap_or(false) {
        Err(NotSaved::Directory)
    } else {
        Err(NotSaved::Failed)
    }
}

/// Copies the theme file `source` into the themes folder in one step.
fn publish(
    themes_dir: &Path,
    source: &Path,
    shown: &str,
    id: Option<&str>,
) -> Result<Published, Failure> {
    let raw = read_theme(source, shown)?;
    let theme_id = id.map_or_else(|| name_of(Path::new(shown)), str::to_owned);
    // As the server checks it, which skips the file otherwise.
    if !is_environment_theme_id(&theme_id) || UNPUBLISHABLE_THEME_IDS.contains(&theme_id.as_str()) {
        return Err(Failure::from(format!(
            "\"{theme_id}\" {INVALID_ID_REASON}. Pass one with --id."
        )));
    }

    let failed = || {
        Failure::from(format!(
            "Could not publish the theme into {}.",
            themes_dir.display()
        ))
    };
    let destination = themes_dir.join(format!("{theme_id}.json"));
    let taken = || {
        Failure::from(format!(
            "{} is a directory, so the theme cannot be published as \"{theme_id}\". Move it, or pass another id with --id.",
            destination.display()
        ))
    };
    std::fs::create_dir_all(themes_dir).map_err(|_| failed())?;
    if is_directory(&destination).map_err(|_| failed())? {
        return Err(taken());
    }

    // The exact text: even a line break more could exceed the size that the server reads.
    let staging = beside(&destination, &format!(".staging-{}", std::process::id()));
    let _ = std::fs::remove_file(&staging);
    let staged = create(&staging, 0o644).and_then(|mut file| file.write_all(raw.as_bytes()));
    let ours = staged.ok().and_then(|()| file_id(&staging));
    let discard = || {
        let _ = std::fs::remove_file(&staging);
    };
    let Some(ours) = ours else {
        discard();
        return Err(failed());
    };
    let backup = save_previous(&destination).map_err(|problem| {
        discard();
        match problem {
            NotSaved::Directory => taken(),
            NotSaved::Failed => failed(),
        }
    })?;
    let is_placed = std::fs::rename(&staging, &destination).is_ok();
    let published = Published {
        theme_id: theme_id.clone(),
        destination: destination.clone(),
        ours,
        backup,
    };
    if is_placed {
        return Ok(published);
    }
    discard();
    published.revert();
    Err(failed())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "theme_tests.rs"]
mod tests;
