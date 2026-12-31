//! The menu of a file: open it on the server's computer, or name it in the chat
//! (`apps/web/src/components/files/useFileContextMenu.ts`).

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use ortres_shared::composer_trigger::serialize_composer_file_link;
use serde_json::{Value, json};

use super::strings;
use crate::live::{self, Live};
use crate::screens::thread::page::{ThreadContext, ThreadEvent};
use crate::screens::thread::panel::shared::absolute;

const FILE_MANAGER: &str = "file-manager";
const EDITORS: [(&str, &str); 20] = [
    ("cursor", "Cursor"),
    ("trae", "Trae"),
    ("kiro", "Kiro"),
    ("vscode", "VS Code"),
    ("vscode-insiders", "VS Code Insiders"),
    ("vscodium", "VSCodium"),
    ("zed", "Zed"),
    ("antigravity", "Antigravity"),
    ("idea", "IntelliJ IDEA"),
    ("aqua", "Aqua"),
    ("clion", "CLion"),
    ("datagrip", "DataGrip"),
    ("dataspell", "DataSpell"),
    ("goland", "GoLand"),
    ("phpstorm", "PhpStorm"),
    ("pycharm", "PyCharm"),
    ("rider", "Rider"),
    ("rubymine", "RubyMine"),
    ("rustrover", "RustRover"),
    ("webstorm", "WebStorm"),
];

/// What the server's computer can open files with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Openers {
    pub file_manager: bool,
    /// The words for showing a file in its folder; `None` when the server cannot.
    pub reveal: Option<&'static str>,
    pub editors: Vec<(&'static str, &'static str)>,
}

impl Openers {
    pub fn of(config: &Value) -> Self {
        let has = |editor: &str| {
            let available = config["availableEditors"].as_array();
            available.is_some_and(|all| all.iter().any(|held| held == editor))
        };
        let file_manager = has(FILE_MANAGER);
        let can_reveal = config["shellRevealInFileManager"].as_bool() == Some(true);
        let reveal = match config["shellRevealInFileManagerKind"].as_str() {
            Some("finder") => strings::REVEAL_FINDER,
            Some("file-explorer") => strings::REVEAL_EXPLORER,
            _ => strings::REVEAL_FILES,
        };
        Self {
            file_manager,
            reveal: (file_manager && can_reveal).then_some(reveal),
            editors: EDITORS.into_iter().filter(|(id, _)| has(id)).collect(),
        }
    }

    pub fn read(cx: &App) -> Self {
        Live::get(cx)
            .and_then(Live::server_config)
            .map(|config| Self::of(&config))
            .unwrap_or_default()
    }
}

/// Something that shows why a file could not be opened.
pub trait ShowsError: Sized + 'static {
    fn show_error(&mut self, title: String, cx: &mut Context<Self>);
}

/// Opens `path` with an editor of the server's computer.
pub fn open_with<V: ShowsError>(
    path: &str,
    editor: &str,
    reveal: bool,
    failed: String,
    cx: &mut Context<V>,
) {
    let mut payload = json!({ "cwd": path, "editor": editor });
    if reveal {
        payload["reveal"] = json!(true);
    }
    live::call(
        cx,
        "shell.openInEditor",
        payload,
        move |view: &mut V, answer, cx| {
            if answer.is_err() {
                view.show_error(failed, cx);
            }
        },
    );
}

/// Adds the entries of `path` to `menu`.
pub fn file_menu<V: ShowsError>(
    menu: PopupMenu,
    path: &str,
    cwd: &str,
    view: &Entity<V>,
    context: &Entity<ThreadContext>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let openers = Openers::read(cx);
    let target = absolute(cwd, path);
    let opens = |label: &str, editor: &'static str, reveal: bool, failed: String| {
        let (view, target) = (view.clone(), target.clone());
        PopupMenuItem::new(label.to_owned()).on_click(move |_, _, cx| {
            view.update(cx, |_, cx| {
                open_with(&target, editor, reveal, failed.clone(), cx);
            });
        })
    };
    let mut menu = menu;
    if openers.file_manager {
        menu = menu.item(opens(
            strings::OPEN,
            FILE_MANAGER,
            false,
            strings::OPEN_FAILED.to_owned(),
        ));
    }
    if let Some(label) = openers.reveal {
        menu = menu.item(opens(
            label,
            FILE_MANAGER,
            true,
            strings::REVEAL_FAILED.to_owned(),
        ));
    }
    if !openers.editors.is_empty() {
        let editors = openers.editors.clone();
        let (view, target) = (view.clone(), target.clone());
        menu = menu.submenu(strings::OPEN_WITH, window, cx, move |menu, _, _| {
            editors.iter().fold(menu, |menu, &(id, label)| {
                let (view, target) = (view.clone(), target.clone());
                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    let failed = strings::EDITOR_FAILED.replace("{editor}", label);
                    view.update(cx, |_, cx| open_with(&target, id, false, failed, cx));
                }))
            })
        });
    }
    if !menu.is_empty() {
        menu = menu.separator();
    }
    let mention = serialize_composer_file_link(path);
    let copied = mention.clone();
    let context = context.clone();
    menu.item(
        PopupMenuItem::new(strings::COPY_MENTION).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
        }),
    )
    .item(
        PopupMenuItem::new(strings::ADD_TO_CHAT).on_click(move |_, _, cx| {
            let text = format!("{mention} ");
            context.update(cx, |_, cx| cx.emit(ThreadEvent::InsertText(text)));
        }),
    )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn offers_only_what_the_server_has() {
        let config = json!({"availableEditors": ["file-manager", "zed", "unknown"],
            "shellRevealInFileManager": true, "shellRevealInFileManagerKind": "finder"});
        let openers = Openers::of(&config);
        assert!(openers.file_manager);
        assert_eq!(openers.reveal, Some("Reveal in Finder"));
        assert_eq!(openers.editors, [("zed", "Zed")]);
        assert_eq!(Openers::of(&json!({})), Openers::default());
    }
}
