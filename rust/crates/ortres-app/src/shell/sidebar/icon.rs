//! A project's icon (`ProjectFavicon.tsx`): what the user picked, else the folder. Only a picked
//! file is loaded, through the address its server signs for it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::SidebarView;
use super::model::field;
use crate::live::Live;
use crate::theme::project_icon;

const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProjectIcon {
    #[default]
    Folder,
    Lucide {
        name: String,
        color: String,
    },
    Monogram {
        text: String,
        color: String,
    },
    Emoji(String),
    File {
        cwd: String,
        path: String,
    },
}

impl ProjectIcon {
    pub fn of(project: &Row) -> Self {
        let text = |value: &Value, key: &str| field(value, key).unwrap_or_default().to_owned();
        let picked = project.get("projectIcon");
        match picked.and_then(|icon| Some((field(icon, "kind")?, icon))) {
            Some(("lucide", icon)) => Self::Lucide {
                name: text(icon, "name"),
                color: text(icon, "color"),
            },
            Some(("monogram", icon)) => Self::Monogram {
                text: text(icon, "text"),
                color: text(icon, "color"),
            },
            Some(("emoji", icon)) => Self::Emoji(text(icon, "emoji")),
            _ => match (project.str("faviconPath"), project.str("workspaceRoot")) {
                (Some(path), Some(cwd)) => Self::File {
                    cwd: cwd.to_owned(),
                    path: path.to_owned(),
                },
                _ => Self::Folder,
            },
        }
    }
}

/// The picked files by environment, folder and path; `None` while loading, and for one that
/// cannot be shown.
pub type Pictures = HashMap<(String, String, String), Option<Arc<Image>>>;

impl SidebarView {
    pub(super) fn project_icon(
        &mut self,
        environment: String,
        icon: &ProjectIcon,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let appearance = self.theme.appearance;
        let folder = self.theme.colors.sidebar_icon_color;
        let frame = div()
            .flex_none()
            .size_4()
            .flex()
            .items_center()
            .justify_center();
        let glyph = || Icon::new(IconName::FolderCode).size_4().text_color(folder);
        match icon {
            ProjectIcon::Folder => frame.child(glyph()),
            ProjectIcon::Lucide { name, color } => {
                let path = SharedString::from(format!("icons/{name}.svg"));
                if matches!(cx.asset_source().load(&path), Ok(Some(_))) {
                    let color = project_icon(color, appearance);
                    frame.child(Icon::empty().path(path).size_4().text_color(color))
                } else {
                    frame.child(glyph())
                }
            }
            ProjectIcon::Monogram { text, color } => {
                let color = project_icon(color, appearance);
                frame
                    .rounded(px(4.))
                    .bg(color.opacity(0.14))
                    .text_color(color)
                    .font_family(self.theme.typography.code_font_family.clone())
                    .text_size(self.theme.typography.text_3xs)
                    .line_height(relative(1.))
                    .font_weight(FontWeight::BOLD)
                    .child(text.clone())
            }
            ProjectIcon::Emoji(emoji) => frame
                .text_size(self.theme.typography.text_2xs)
                .child(emoji.clone()),
            ProjectIcon::File { cwd, path } => {
                match self.picture((environment, cwd.clone(), path.clone()), cx) {
                    Some(image) => frame.child(img(image).size_4()),
                    None => frame.child(glyph()),
                }
            }
        }
        .into_any_element()
    }

    fn picture(
        &mut self,
        key: (String, String, String),
        cx: &mut Context<Self>,
    ) -> Option<Arc<Image>> {
        if let Some(held) = self.pictures.get(&key) {
            return held.clone();
        }
        let data = Live::get(cx).and_then(Live::data).cloned()?;
        self.pictures.insert(key.clone(), None);
        cx.spawn(async move |this, cx| {
            let (environment, cwd, path) = &key;
            let resource = json!({ "_tag": "project-favicon", "cwd": cwd, "path": path });
            let payload = json!({ "resource": resource });
            let reply = data.call(Some(environment), "assets.createUrl", payload);
            let Ok(reply) = reply.await else {
                return;
            };
            let held = data.environment(Some(environment)).ok();
            let session = held.and_then(|held| held.session());
            let url = reply.get("relativeUrl").and_then(Value::as_str);
            let (Some(session), Some(url)) = (session, url) else {
                return;
            };
            let file = session.http().asset(url, MAX_FILE_BYTES, FETCH_TIMEOUT);
            let Ok(bytes) = file.await else {
                return;
            };
            let Some(format) = format(&bytes) else {
                return;
            };
            let image = Arc::new(Image::from_bytes(format, bytes));
            let _ = this.update(cx, |this, cx| {
                this.pictures.insert(key, Some(image));
                cx.notify();
            });
        })
        .detach();
        None
    }
}

/// The format by the file's first bytes.
fn format(bytes: &[u8]) -> Option<ImageFormat> {
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    if starts(b"\x89PNG") {
        Some(ImageFormat::Png)
    } else if starts(b"\xff\xd8\xff") {
        Some(ImageFormat::Jpeg)
    } else if starts(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if starts(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(ImageFormat::Webp)
    } else {
        let head = String::from_utf8_lossy(bytes.get(..256).unwrap_or(bytes));
        head.contains("<svg").then_some(ImageFormat::Svg)
    }
}
