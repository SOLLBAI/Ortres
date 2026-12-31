//! What a project script is, and which others a change to one touches (`projectScripts.ts`,
//! `useProjectScriptEditing.ts`).

use gpui_kit::Keystroke;
use gpui_kit::assets::IconName;
use ortres_shared::project_scripts::resolve_project_scripts;
use serde_json::{Value, json};

use super::strings;

/// `MAX_SCRIPT_ID_LENGTH`
const ID_LENGTH: usize = 24;

pub const ICONS: [(&str, &str, IconName); 6] = [
    ("play", "Play", IconName::Play),
    ("test", "Test", IconName::FlaskConical),
    ("lint", "Lint", IconName::ListChecks),
    ("configure", "Configure", IconName::Wrench),
    ("build", "Build", IconName::Hammer),
    ("debug", "Debug", IconName::Bug),
];

pub fn icon(script: &Value) -> IconName {
    let wanted = script["icon"].as_str();
    let found = ICONS.into_iter().find(|(id, _, _)| Some(*id) == wanted);
    found.map_or(IconName::Play, |(_, _, icon)| icon)
}

/// What the dialog edits (`NewProjectScriptInput`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub name: String,
    pub command: String,
    pub icon: String,
    pub on_create: bool,
    pub wait: bool,
    pub on_settle: bool,
    pub stop_on_settle: bool,
    pub keybinding: String,
    pub preview_url: String,
    pub open_preview: bool,
}

pub fn text<'a>(script: &'a Value, key: &str) -> &'a str {
    script[key].as_str().unwrap_or_default()
}

pub fn flag(script: &Value, key: &str) -> bool {
    script[key] == Value::Bool(true)
}

impl Draft {
    /// The values of a script, or of one offered by the project's own file.
    pub fn of(script: &Value, keybinding: Option<String>) -> Self {
        let on_create = flag(script, "runOnWorktreeCreate");
        let icon = text(script, "icon");
        Self {
            name: text(script, "name").to_owned(),
            command: text(script, "command").to_owned(),
            icon: if icon.is_empty() { "play" } else { icon }.to_owned(),
            on_create,
            wait: on_create && script["async"] == Value::Bool(false),
            on_settle: flag(script, "runOnSettle"),
            stop_on_settle: flag(script, "stopOnSettle"),
            keybinding: keybinding.unwrap_or_default(),
            preview_url: text(script, "previewUrl").to_owned(),
            open_preview: flag(script, "autoOpenPreview"),
        }
    }

    pub fn problem(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            Some(strings::NAME_REQUIRED)
        } else if self.command.trim().is_empty() {
            Some(strings::COMMAND_REQUIRED)
        } else {
            None
        }
    }

    /// `buildProjectScript`
    fn build(&self, id: &str) -> Value {
        let mut script = json!({
            "id": id,
            "name": self.name.trim(),
            "command": self.command.trim(),
            "icon": self.icon,
            "runOnWorktreeCreate": self.on_create,
        });
        if self.on_create && self.wait {
            script["async"] = json!(false);
        }
        if self.on_settle {
            script["runOnSettle"] = json!(true);
        }
        if self.stop_on_settle {
            script["stopOnSettle"] = json!(true);
        }
        let url = self.preview_url.trim();
        if !url.is_empty() {
            script["previewUrl"] = json!(url);
            script["autoOpenPreview"] = json!(self.open_preview);
        }
        script
    }
}

/// `nextProjectScriptId`
pub fn next_id(name: &str, taken: &[Value]) -> String {
    let mut base = String::new();
    for letter in name.trim().to_lowercase().chars() {
        if letter.is_ascii_alphanumeric() {
            base.push(letter);
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
    }
    base.truncate(ID_LENGTH);
    let base = match base.trim_end_matches('-') {
        "" => "script",
        base => base,
    };
    let is_free = |id: &str| taken.iter().all(|script| script["id"] != id);
    let mut id = base.to_owned();
    let mut number = 2;
    while !is_free(&id) {
        let end = format!("-{number}");
        let kept = base.len().min(ID_LENGTH - end.len());
        id = format!("{}{end}", base.get(..kept).unwrap_or(base));
        number += 1;
    }
    id
}

/// The scripts after `draft` is saved as `id`. Only one script runs for a new worktree and only
/// one when a thread settles, so the others give that up (`releaseClaimedRoles`).
pub fn with_script(scripts: &[Value], id: &str, draft: &Draft) -> Vec<Value> {
    let saved = draft.build(id);
    let mut found = false;
    let mut next: Vec<Value> = scripts
        .iter()
        .map(|script| {
            if script["id"] == id {
                found = true;
                return saved.clone();
            }
            let mut script = script.clone();
            for (taken, role) in [
                (draft.on_create, "runOnWorktreeCreate"),
                (draft.on_settle, "runOnSettle"),
            ] {
                if taken && flag(&script, role) {
                    script[role] = json!(false);
                }
            }
            script
        })
        .collect();
    if !found {
        next.push(saved);
    }
    next
}

/// The script that the button runs: the one used last, or the first the user starts by hand.
pub fn primary<'a>(scripts: &'a [Value], last: Option<&str>) -> Option<&'a Value> {
    let by_hand = |script: &&Value| !flag(script, "runOnSettle");
    scripts
        .iter()
        .find(|script| last.is_some() && script["id"].as_str() == last)
        .or_else(|| {
            let mut manual = scripts.iter().filter(by_hand);
            manual.find(|script| !flag(script, "runOnWorktreeCreate"))
        })
        .or_else(|| scripts.iter().find(by_hand))
}

/// `projectScriptMenuLabel`
pub fn menu_label(script: &Value) -> String {
    let label = match (
        flag(script, "runOnWorktreeCreate"),
        flag(script, "runOnSettle"),
    ) {
        (true, true) => strings::SETUP_AND_SETTLE,
        (true, false) => strings::SETUP,
        (false, true) => strings::ON_SETTLE,
        (false, false) => "{name}",
    };
    label.replace("{name}", text(script, "name"))
}

/// The scripts of the project's file that the project does not have yet.
pub fn importable(scripts: &[Value], from_file: &[Value]) -> Vec<Value> {
    let is_new = |offered: &&Value| {
        scripts.iter().all(|script| {
            script["command"] != offered["command"]
                && text(script, "name").to_lowercase() != text(offered, "name").to_lowercase()
        })
    };
    from_file.iter().filter(is_new).cloned().collect()
}

pub fn run_command(id: &str) -> String {
    format!("script.{id}.run")
}

fn shortcut_text(binding: &Value) -> String {
    let shortcut = &binding["shortcut"];
    let modifiers = [
        ("modKey", "mod"),
        ("ctrlKey", "ctrl"),
        ("metaKey", "meta"),
        ("altKey", "alt"),
        ("shiftKey", "shift"),
    ];
    let held = modifiers.iter().filter(|(key, _)| flag(shortcut, key));
    let mut parts: Vec<&str> = held.map(|(_, name)| *name).collect();
    parts.push(match text(shortcut, "key") {
        " " => "space",
        "escape" => "esc",
        key => key,
    });
    parts.join("+")
}

/// `keybindingValueForCommand`
pub fn keybinding(keybindings: &Value, command: &str) -> Option<String> {
    let bindings = keybindings.as_array()?;
    let binding = bindings.iter().rfind(|it| it["command"] == command)?;
    Some(shortcut_text(binding))
}

/// How a shortcut is shown in a menu.
pub fn shortcut_label(keybinding: &str) -> String {
    let is_mac = cfg!(target_os = "macos");
    let chord = crate::shell::shortcuts::KeyChord::parse(keybinding);
    chord.map_or_else(|| keybinding.to_owned(), |chord| chord.display(is_mac))
}

/// `keybindingFromKeyboardEvent`
pub fn recorded_keybinding(keystroke: &Keystroke) -> String {
    let held = &keystroke.modifiers;
    let (primary, other) = if cfg!(target_os = "macos") {
        ((held.platform, "mod"), (held.control, "ctrl"))
    } else {
        ((held.control, "mod"), (held.platform, "meta"))
    };
    let modifiers = [primary, other, (held.alt, "alt"), (held.shift, "shift")];
    let mut parts: Vec<&str> = modifiers
        .iter()
        .filter(|(is_held, _)| *is_held)
        .map(|(_, name)| *name)
        .collect();
    let key = keystroke.key.to_lowercase();
    parts.push(match key.as_str() {
        "up" => "arrowup",
        "down" => "arrowdown",
        "left" => "arrowleft",
        "right" => "arrowright",
        "escape" => "esc",
        " " => "space",
        key => key,
    });
    parts.join("+")
}

/// The calls that save `scripts` and then the shortcut of `id`, in order.
pub struct Save<'a> {
    pub config: &'a Value,
    pub project_id: &'a str,
    /// Each project of the server with its own scripts.
    pub projects: &'a [(String, Vec<Value>)],
    pub scripts: &'a [Value],
    pub id: &'a str,
    /// The shortcut to have now; `None` leaves it as it is.
    pub keybinding: Option<&'a str>,
}

impl Save<'_> {
    pub fn requests(&self) -> Vec<(&'static str, Value)> {
        let settings = &self.config["settings"];
        let overrides = self
            .config
            .pointer("/environment/capabilities/projectSettingsOverrides");
        let project = self.project_id;
        let patch = if overrides == Some(&Value::Bool(true)) {
            let held = settings["projectSettingsOverrides"].get(project);
            let mut entry = held.cloned().unwrap_or_else(|| json!({}));
            entry["defaultProjectScripts"] = json!(self.scripts);
            json!({ "projectSettingsOverrides": { project: entry } })
        } else {
            json!({ "projectScriptOverrides": { project: self.scripts } })
        };
        let mut requests = vec![("server.updateSettings", json!({ "patch": patch }))];
        let command = run_command(self.id);
        let held = keybinding(&self.config["keybindings"], &command).unwrap_or_default();
        let Some(wanted) = self.keybinding.map(str::trim).filter(|it| *it != held) else {
            return requests;
        };
        // Another project's script with this name still uses the shortcut.
        if wanted.is_empty() && self.is_used_elsewhere() {
            return requests;
        }
        let bindings = self.config["keybindings"].as_array();
        let mut previous: Vec<Value> = bindings
            .into_iter()
            .flatten()
            .filter(|it| it["command"] == command.as_str() && it["whenAst"].is_null())
            .map(|it| json!({ "key": shortcut_text(it), "command": command }))
            .collect();
        let replaced = if wanted.is_empty() {
            None
        } else {
            previous.pop()
        };
        requests.extend(
            previous
                .into_iter()
                .map(|rule| ("server.removeKeybinding", rule)),
        );
        if !wanted.is_empty() {
            let mut rule = json!({ "key": wanted, "command": command });
            if let Some(replaced) = replaced.filter(|rule| rule["key"] != wanted) {
                rule["replace"] = replaced;
            }
            requests.push(("server.upsertKeybinding", rule));
        }
        requests
    }

    fn is_used_elsewhere(&self) -> bool {
        let has = |scripts: &[Value]| scripts.iter().any(|script| script["id"] == self.id);
        let settings = &self.config["settings"];
        let is_kept = has(self.scripts);
        let defaults = settings["defaultProjectScripts"].as_array();
        !is_kept
            && (defaults.is_some_and(|scripts| has(scripts))
                || self
                    .projects
                    .iter()
                    .filter(|(id, _)| id != self.project_id)
                    .any(|(id, own)| has(&resolve_project_scripts(settings, id, own))))
    }
}
