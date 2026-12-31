//! Opening a folder in the running app from the command line (`DesktopAppActivation*.ts`,
//! `desktopAppActivation.ts`). What arrives is untrusted: only this one request is taken, and
//! all it can do is show a folder of this machine as a project with a new thread.

use std::path::Path;
use std::time::Duration;

use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data::ORCHESTRATION_OPERATE;
use crate::live::commands::{holds, new_id, notify, now_ms, reason};
use crate::live::{self, Live};
use crate::screens::add_project::model::{project_title, same_folder};

const VERSION: u32 = 1;
const KIND: &str = "open-workspace";
/// As long as the old app waited for its window.
const PATIENCE: Duration = Duration::from_secs(15);
const RETRY: Duration = Duration::from_millis(200);

const FAILED: &str = "Ortres could not add the project.";
const TOO_LATE: &str = "The desktop app did not finish opening the project in time.";
const NOT_CONNECTED: &str = "The desktop app's primary local environment is not connected.";

/// `DesktopAppActivationRequest`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    version: u32,
    request_id: String,
    #[serde(rename = "type")]
    kind: String,
    workspace_root: String,
    platform: String,
}

#[derive(Debug, thiserror::Error)]
#[error("That folder cannot be opened.")]
pub struct Refused;

/// This machine, as the request names it.
fn platform_here() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

impl Workspace {
    /// The request for `folder`, taken from the current folder when it is relative.
    pub fn of(folder: &Path) -> Result<Self, Refused> {
        let root = std::path::absolute(folder).map_err(|_| Refused)?;
        let request = Self {
            version: VERSION,
            request_id: new_id(),
            kind: KIND.to_owned(),
            workspace_root: root.to_str().ok_or(Refused)?.to_owned(),
            platform: platform_here().to_owned(),
        };
        request.checked().ok_or(Refused)
    }

    /// The request in `text`; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str::<Self>(text).ok()?.checked()
    }

    fn checked(mut self) -> Option<Self> {
        self.request_id = self.request_id.trim().to_owned();
        self.workspace_root = self.workspace_root.trim().to_owned();
        let known = matches!(self.platform.as_str(), "win32" | "darwin" | "linux");
        // A path of another system is turned down later, with its own words.
        let absolute =
            self.platform != platform_here() || Path::new(&self.workspace_root).is_absolute();
        let sound = self.version == VERSION
            && self.kind == KIND
            && known
            && absolute
            && !self.request_id.is_empty()
            && !self.workspace_root.is_empty()
            && !self.workspace_root.chars().any(char::is_control);
        sound.then_some(self)
    }

    pub fn workspace_root(&self) -> &str {
        &self.workspace_root
    }

    /// Why a server on `os` cannot take this path.
    pub fn mismatch(&self, os: &str) -> Option<String> {
        let ours = match self.platform.as_str() {
            "win32" => "windows",
            other => other,
        };
        (ours != os).then(|| {
            format!(
                "The command path is for {ours}, but the desktop app's primary environment uses \
                 {os}. Cross-platform path mapping is not supported."
            )
        })
    }
}

/// Shows the window and opens the folder once the server's projects are here.
pub fn open(request: Workspace, cx: &mut App) {
    super::window::open(cx);
    cx.spawn(async move |cx| {
        let mut waited = Duration::ZERO;
        while !cx.update(|cx| try_open(&request, cx)) {
            if waited >= PATIENCE {
                cx.update(|cx| {
                    let connected = Live::get(cx).and_then(Live::shell).is_some();
                    say(if connected { TOO_LATE } else { NOT_CONNECTED }, cx);
                });
                return;
            }
            cx.background_executor().timer(RETRY).await;
            waited += RETRY;
        }
    })
    .detach();
}

fn say(message: &str, cx: &mut App) {
    match cx.windows().first().copied() {
        Some(window) => notify(window, Notification::error(message.to_owned()), cx),
        None => eprintln!("{message}"),
    }
}

/// Whether the request is dealt with; `false` while the app is not ready for it.
fn try_open(request: &Workspace, cx: &mut App) -> bool {
    let Some(live) = Live::get(cx) else {
        return false;
    };
    let shell = live.shell();
    let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
    let (Some(snapshot), Some(config)) = (snapshot, live.server_config()) else {
        return false;
    };
    if cx.windows().is_empty() {
        return false;
    }
    let os = config
        .pointer("/environment/platform/os")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if let Some(message) = request.mismatch(os) {
        say(&message, cx);
        return true;
    }
    let root = request.workspace_root();
    let existing = snapshot.projects.iter().find(|project| {
        project
            .str("workspaceRoot")
            .is_some_and(|it| same_folder(it, root))
    });
    let (command, project) = match existing {
        Some(found) => {
            let project = found.id().to_owned();
            // Opening an archived project's folder again brings the project back.
            let command = found.str("archivedAt").is_some().then(|| {
                json!({
                    "type": "project.update",
                    "commandId": new_id(),
                    "projectId": project,
                    "archived": false,
                })
            });
            (command, project)
        }
        None => {
            let project = new_id();
            let command = json!({
                "type": "project.create",
                "commandId": new_id(),
                "projectId": project,
                "title": project_title(root),
                "workspaceRoot": root,
                "createWorkspaceRootIfMissing": false,
                "defaultModelSelection": null,
                "createdAt": crate::screens::snooze::iso_from_ms(now_ms()),
            });
            (Some(command), project)
        }
    };
    let Some(command) = command else {
        new_thread(&project, cx);
        return true;
    };
    if !holds(cx, ORCHESTRATION_OPERATE) {
        say(FAILED, cx);
        return true;
    }
    let answer = live::request(cx, move |data| async move {
        data.call(None, "projects.mutate", command).await
    });
    cx.spawn(async move |cx| {
        let answer = answer.await;
        cx.update(|cx| match answer {
            Ok(_) => new_thread(&project, cx),
            Err(error) => say(&format!("{FAILED} {}", reason(&error)), cx),
        });
    })
    .detach();
    true
}

fn new_thread(project: &str, cx: &mut App) {
    // Project ids are UUIDs, which need no escaping.
    super::window::open_at(format!("/new?project={project}"), cx);
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn request(change: impl FnOnce(&mut Value)) -> Option<Workspace> {
        let root = if cfg!(windows) { "C:\\shop" } else { "/shop" };
        let mut value = json!({
            "version": 1,
            "requestId": "one",
            "type": "open-workspace",
            "workspaceRoot": root,
            "platform": platform_here(),
        });
        change(&mut value);
        Workspace::parse(&value.to_string())
    }

    #[test]
    fn only_a_sound_request_to_open_a_folder_is_taken() {
        assert!(request(|_| {}).is_some());
        assert!(request(|it| it["version"] = json!(2)).is_none());
        assert!(request(|it| it["type"] = json!("run-command")).is_none());
        assert!(request(|it| it["requestId"] = json!("  ")).is_none());
        assert!(request(|it| it["workspaceRoot"] = json!("")).is_none());
        assert!(request(|it| it["workspaceRoot"] = json!("shop")).is_none());
        assert!(request(|it| it["workspaceRoot"] = json!("/shop\nquit")).is_none());
        assert!(request(|it| it["platform"] = json!("plan9")).is_none());
        assert!(Workspace::parse("open").is_none());
        let relative = Workspace::of(Path::new("shop")).unwrap();
        assert!(Path::new(relative.workspace_root()).is_absolute());
    }

    #[test]
    fn a_path_of_another_system_is_turned_down() {
        let request = request(|it| {
            it["platform"] = json!("linux");
            it["workspaceRoot"] = json!("/shop");
        })
        .unwrap();
        assert_eq!(request.mismatch("linux"), None);
        assert!(request.mismatch("windows").unwrap().contains("linux"));
    }
}
