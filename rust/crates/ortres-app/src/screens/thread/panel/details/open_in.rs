//! Opens the thread's folder in an editor of the server's computer (`OpenInPicker.tsx`).

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::*;
use serde_json::{Value, json};

use super::{DetailsView, row, strings};
use crate::data::ORCHESTRATION_OPERATE;
use crate::live::commands::{holds, notify_failure};
use crate::live::{self, Live};
use crate::theme::Theme;

/// The web app keeps this choice in the browser, outside its settings.
const LAST_EDITOR: &str = "lastEditor";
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

/// The editor's own mark, in its colours; the parts without one take `color`.
fn mark(id: &str, color: Hsla) -> Option<Img> {
    let svg = match id {
        "cursor" => include_str!("../../../../../assets/editors/cursor.svg"),
        "trae" => include_str!("../../../../../assets/editors/trae.svg"),
        "kiro" => include_str!("../../../../../assets/editors/kiro.svg"),
        "vscode" => include_str!("../../../../../assets/editors/vscode.svg"),
        "vscode-insiders" => include_str!("../../../../../assets/editors/vscode-insiders.svg"),
        "vscodium" => include_str!("../../../../../assets/editors/vscodium.svg"),
        "zed" => include_str!("../../../../../assets/editors/zed.svg"),
        "antigravity" => include_str!("../../../../../assets/editors/antigravity.svg"),
        "idea" => include_str!("../../../../../assets/editors/idea.svg"),
        "aqua" => include_str!("../../../../../assets/editors/aqua.svg"),
        "clion" => include_str!("../../../../../assets/editors/clion.svg"),
        "datagrip" => include_str!("../../../../../assets/editors/datagrip.svg"),
        "dataspell" => include_str!("../../../../../assets/editors/dataspell.svg"),
        "goland" => include_str!("../../../../../assets/editors/goland.svg"),
        "phpstorm" => include_str!("../../../../../assets/editors/phpstorm.svg"),
        "pycharm" => include_str!("../../../../../assets/editors/pycharm.svg"),
        "rider" => include_str!("../../../../../assets/editors/rider.svg"),
        "rubymine" => include_str!("../../../../../assets/editors/rubymine.svg"),
        "rustrover" => include_str!("../../../../../assets/editors/rustrover.svg"),
        "webstorm" => include_str!("../../../../../assets/editors/webstorm.svg"),
        FILE_MANAGER if cfg!(target_os = "windows") => {
            include_str!("../../../../../assets/editors/file-explorer.svg")
        }
        _ => return None,
    };
    let color = Rgba::from(color);
    let part = |value: f32| (value * 255.).round() as u8;
    let painted = format!(
        "<svg color=\"#{:02x}{:02x}{:02x}\"",
        part(color.r),
        part(color.g),
        part(color.b)
    );
    let svg = svg.replacen("<svg", &painted, 1).into_bytes();
    let image = Image::from_bytes(ImageFormat::Svg, svg);
    Some(img(Arc::new(image)).size(px(16.)).flex_shrink_0())
}

/// The editors the server found, in the web app's order, and the one to use without asking.
pub fn editors(
    available: &Value,
    last: Option<&str>,
) -> (Vec<(&'static str, &'static str)>, Option<&'static str>) {
    let is_there = |id: &str| {
        let available = available.as_array();
        available.is_some_and(|all| all.iter().any(|held| held == id))
    };
    let files = if cfg!(target_os = "macos") {
        strings::FINDER
    } else if cfg!(target_os = "windows") {
        strings::EXPLORER
    } else {
        strings::FILES
    };
    let all: Vec<_> = EDITORS
        .into_iter()
        .chain([(FILE_MANAGER, files)])
        .filter(|(id, _)| is_there(id))
        .collect();
    let chosen = all.iter().find(|(id, _)| Some(*id) == last);
    let chosen = chosen.or_else(|| all.first()).map(|(id, _)| *id);
    (all, chosen)
}

/// The editor used last, or the first the server found.
pub fn preferred_editor(cx: &App) -> Option<&'static str> {
    let config = Live::get(cx).and_then(Live::server_config);
    let available = config.map_or(Value::Null, |config| config["availableEditors"].clone());
    let last = super::items::preferences(cx)[LAST_EDITOR]
        .as_str()
        .map(str::to_owned);
    editors(&available, last.as_deref()).1
}

/// Opens `folder` in the editor used last, or the first the server found.
pub fn open_favorite<T: 'static>(folder: &str, window: &mut Window, cx: &mut Context<T>) {
    if let Some(editor) = preferred_editor(cx)
        && holds(cx, ORCHESTRATION_OPERATE)
    {
        open(folder, editor, window, cx);
    }
}

fn open<T: 'static>(folder: &str, editor: &str, window: &mut Window, cx: &mut Context<T>) {
    // Forgetting which editor was last is no reason to not open it.
    let _ = live::save_preferences(cx, &[(LAST_EDITOR, json!(editor))]);
    let request = json!({ "cwd": folder, "editor": editor });
    let handle = window.window_handle();
    live::call(cx, "shell.openInEditor", request, move |_, answer, cx| {
        if let Err(error) = answer {
            notify_failure(handle, strings::OPEN_FAILED, &error, cx);
        }
    });
}

pub fn render(cwd: &str, theme: &Theme, cx: &mut Context<DetailsView>) -> AnyElement {
    let config = Live::get(cx).and_then(Live::server_config);
    let available = config.map_or(Value::Null, |config| config["availableEditors"].clone());
    let last = super::items::preferences(cx)[LAST_EDITOR]
        .as_str()
        .map(str::to_owned);
    let (editors, chosen) = editors(&available, last.as_deref());
    let label = editors.iter().find(|(id, _)| Some(*id) == chosen);
    let label = label.map_or(strings::OPEN_IN_EDITOR.to_owned(), |(_, name)| {
        strings::OPEN_IN.replace("{editor}", name)
    });
    let allowed = holds(cx, ORCHESTRATION_OPERATE);
    let icon = chosen
        .and_then(|editor| mark(editor, theme.colors.foreground))
        .map(IntoElement::into_any_element);
    let icon = icon.unwrap_or_else(|| {
        let name = if chosen == Some(FILE_MANAGER) {
            IconName::Folder
        } else if chosen.is_some() {
            IconName::CodeXml
        } else {
            IconName::SquareArrowOutUpRight
        };
        row::icon(name, theme).into_any_element()
    });
    let (folder, picked_folder) = (cwd.to_owned(), cwd.to_owned());
    let view = cx.weak_entity();
    h_flex()
        .id("open-in")
        .role(Role::Group)
        .aria_label(strings::OPEN_IN_EDITOR)
        .w_full()
        .child(
            div().flex_1().min_w_0().child(
                row::button(
                    "open-in-editor",
                    label.clone(),
                    row::content(icon, label.clone(), theme),
                )
                .tooltip(label)
                .disabled(chosen.is_none() || !allowed)
                .on_click(cx.listener(move |_, _, window, cx| {
                    if let Some(editor) = chosen {
                        open(&folder, editor, window, cx);
                    }
                })),
            ),
        )
        .child(
            row::more("open-in-options", strings::CHOOSE_EDITOR, theme)
                .disabled(!allowed)
                .dropdown_menu(move |menu, _, _| {
                    if editors.is_empty() {
                        return menu.item(PopupMenuItem::new(strings::NO_EDITORS).disabled(true));
                    }
                    editors.iter().fold(menu, |menu, (id, name)| {
                        let id = *id;
                        let (view, folder) = (view.clone(), picked_folder.clone());
                        let icon = if id == FILE_MANAGER {
                            IconName::Folder
                        } else {
                            IconName::CodeXml
                        };
                        menu.item(
                            PopupMenuItem::new(*name)
                                .icon(Icon::new(icon))
                                .checked(Some(id) == chosen)
                                .on_click(move |_, window, cx| {
                                    let _ = view.update(cx, |_, cx| {
                                        open(&folder, id, window, cx);
                                    });
                                }),
                        )
                    })
                }),
        )
        .into_any_element()
}
