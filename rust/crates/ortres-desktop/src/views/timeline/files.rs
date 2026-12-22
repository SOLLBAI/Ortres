//! Opens a file a message links to in an editor (`useOpenInPreferredEditor` in
//! `apps/web/src/editorPreferences.ts`).

use eframe::egui::Ui;
use ortres_shared::markdown_file_links::FilePosition;
use serde_json::{Value, json};

use super::{Request, Shown, body};
use crate::i18n::I18n;
use crate::server::Server;

const OPEN_IN_EDITOR: &str = "shell.openInEditor";
const FILE_MANAGER: &str = "file-manager";

/// What to ask of the server, whose editors come most wanted first. A file manager is only asked
/// to point at the file: told to open it, it would run a program a message linked to.
fn request(file: &FilePosition, workspace: Option<&str>, config: &Value) -> Option<Value> {
    let editors = config.get("availableEditors")?.as_array()?;
    let editor = editors.iter().find_map(Value::as_str)?;
    let mut position = json!({});
    if let Some(line) = file.line {
        position["line"] = line.into();
    }
    if let Some(column) = file.column {
        position["column"] = column.into();
    }
    let mut request = json!({"cwd": file.path, "editor": editor, "position": position});
    if let Some(workspace) = workspace {
        request["projectRoot"] = workspace.into();
    }
    if editor == FILE_MANAGER {
        let can_point = config
            .get("shellRevealInFileManager")
            .and_then(Value::as_bool);
        if can_point != Some(true) {
            return None;
        }
        request["reveal"] = true.into();
    }
    Some(request)
}

impl Shown {
    pub(super) fn open_file(&mut self, ui: &Ui, server: &Server, i18n: &I18n, file: FilePosition) {
        let failure = i18n.t("Unable to open file");
        let problem = self.body.problem();
        let session = server
            .connection
            .session()
            // An editor would open on the other computer.
            .filter(|_| server.connection.is_loopback());
        let request = session.as_ref().and_then(|session| {
            request(
                &file,
                self.workspace.as_deref(),
                session.server_config().as_deref()?,
            )
        });
        let (Some(session), Some(request)) = (session, request) else {
            *body::lock(&problem) = Some(format!("{failure}: {}", file.path));
            return;
        };
        let ctx = ui.ctx().clone();
        let task = server.runtime().spawn(async move {
            if let Err(error) = session.rpc().call(OPEN_IN_EDITOR, request).await {
                *body::lock(&problem) = Some(format!("{failure}: {error}"));
                ctx.request_repaint();
            }
        });
        self.requests.retain(|request| !request.0.is_finished());
        self.requests.push(Request(task.abort_handle()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_first_editor_and_only_points_with_a_file_manager() {
        let file = FilePosition {
            path: "C:\\repo\\a.rs".into(),
            line: Some(7),
            column: None,
        };
        let ask = |config| request(&file, Some("C:\\repo"), &config);
        assert_eq!(
            ask(json!({"availableEditors": ["vscode", "file-manager"]})),
            Some(
                json!({"cwd": "C:\\repo\\a.rs", "editor": "vscode", "position": {"line": 7},
                "projectRoot": "C:\\repo"})
            )
        );
        let only = json!({"availableEditors": ["file-manager"]});
        assert_eq!(ask(only.clone()), None);
        let mut points = only;
        points["shellRevealInFileManager"] = true.into();
        assert_eq!(
            ask(points).map(|request| request["reveal"].clone()),
            Some(true.into())
        );
        assert_eq!(ask(json!({"availableEditors": []})), None);
    }
}
