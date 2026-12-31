//! A file that this window cannot draw: its name, its size, and ways to open it elsewhere.

mod strings;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::preview::is_loopback_host;

use super::load::{Place, read_bytes};
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::shared::{file_name, size_label};
use crate::theme::Theme;
use crate::ui::{Button, ButtonVariant, Empty, EmptyMediaVariant};

pub const SCREEN_ID: &str = "D7";
pub const IMPLEMENTED: bool = true;

/// A document is shown in a file tab, so its address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// No tab of its own: [`super::FileView`] shows the page of a document.
pub fn part(_: &Entity<ThreadContext>, _: &mut Window, _: &mut App) -> Option<AnyView> {
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Audio,
    Video,
    Document,
    /// Nobody knows what it is. It can be a program, so it is saved but never started from here.
    Unknown,
}

pub struct DocumentView {
    place: Place,
    /// The page of the thread in the web app.
    web_page: Option<String>,
    media: Media,
    size: Option<usize>,
    bytes: Option<Arc<Vec<u8>>>,
    busy: bool,
    error: Option<String>,
}

/// The file itself, when the server runs on this computer.
fn local_file(place: &Place, cx: &App) -> Option<PathBuf> {
    let base = Live::get(cx)?.web_base_url()?;
    let host = base.split("://").nth(1)?.split('/').next()?;
    let host = match host.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
        _ => host,
    };
    let path = PathBuf::from(place.absolute());
    (is_loopback_host(host) && path.is_file()).then_some(path)
}

/// Writes a copy to a folder of its own, so two files of one name do not mix.
fn write_copy(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    static COPIES: AtomicU64 = AtomicU64::new(0);
    let copy = COPIES.fetch_add(1, Ordering::Relaxed);
    let folder = std::env::temp_dir()
        .join("ortres-open")
        .join(format!("{}-{copy}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Asks where to put a file and writes it there.
pub fn save_as(name: &str, bytes: Arc<Vec<u8>>, cx: &mut App) {
    let folder = std::env::home_dir().unwrap_or_default();
    let chosen = cx.prompt_for_new_path(&folder, Some(name));
    cx.background_executor()
        .spawn(async move {
            if let Ok(Ok(Some(path))) = chosen.await {
                // The system's own dialog has just checked the place.
                let _ = std::fs::write(path, bytes.as_slice());
            }
        })
        .detach();
}

impl DocumentView {
    pub fn new(
        place: Place,
        media: Media,
        bytes: Option<Arc<Vec<u8>>>,
        web_page: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let size = bytes.as_ref().map(|bytes| bytes.len()).or_else(|| {
            let file = std::fs::metadata(local_file(&place, cx)?).ok()?;
            usize::try_from(file.len()).ok()
        });
        Self {
            place,
            web_page,
            media,
            size,
            bytes,
            busy: false,
            error: None,
        }
    }

    pub fn shows(&self, media: Media, bytes: Option<&Vec<u8>>) -> bool {
        self.media == media && self.bytes.as_deref() == bytes
    }

    /// Reads the file if that was not done yet, then hands it to `done`.
    fn with_bytes(
        &mut self,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Arc<Vec<u8>>, &mut Context<Self>) + 'static,
    ) {
        if let Some(bytes) = self.bytes.clone() {
            done(self, bytes, cx);
            return;
        }
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let place = self.place.clone();
        live::run(
            cx,
            move |data| async move { Ok(read_bytes(&data, &place).await) },
            move |this, answer, cx| {
                this.busy = false;
                match answer {
                    Ok(Ok(bytes)) => {
                        let bytes = Arc::new(bytes);
                        this.size = Some(bytes.len());
                        this.bytes = Some(bytes.clone());
                        done(this, bytes, cx);
                    }
                    Ok(Err(error)) => this.error = Some(error),
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = local_file(&self.place, cx) {
            cx.open_with_system(&path);
            return;
        }
        self.with_bytes(cx, |this, bytes, cx| {
            let name = file_name(&this.place.path).to_owned();
            match write_copy(&name, &bytes) {
                Ok(path) => cx.open_with_system(&path),
                Err(_) => this.error = Some(strings::FAILED.to_owned()),
            }
            cx.notify();
        });
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.with_bytes(cx, |this, bytes, cx| {
            save_as(file_name(&this.place.path), bytes, cx);
        });
    }
}

impl Render for DocumentView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let name = file_name(&self.place.path).to_owned();
        let icon = match self.media {
            Media::Audio | Media::Video => IconName::Play,
            Media::Document => IconName::FileText,
            Media::Unknown => IconName::File,
        };
        let extension = Path::new(&name)
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()));
        let mut about = vec![strings::NO_PREVIEW.to_owned()];
        if let Some(size) = self.size {
            about.insert(0, size_label(size));
        }
        let web_page = self.web_page.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap_2()
            .when(self.media != Media::Unknown, |actions| {
                actions.child(
                    Button::new("document-open")
                        .label(strings::OPEN)
                        .loading(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                )
            })
            .when(self.media == Media::Unknown, |actions| {
                actions.child(
                    Button::new("document-save")
                        .label(strings::SAVE)
                        .variant(ButtonVariant::Outline)
                        .loading(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                )
            })
            .when_some(web_page, |actions, page| {
                actions.child(
                    Button::new("document-web")
                        .label(strings::OPEN_WEB)
                        .variant(ButtonVariant::Outline)
                        .on_click(move |_, _, cx| cx.open_url(&page)),
                )
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                Empty::new("document")
                    .icon(icon, EmptyMediaVariant::Icon)
                    .title(name)
                    .description(about.join(" · "))
                    .action(actions),
            )
            .when(self.media == Media::Unknown, |page| {
                page.when_some(extension, |page, extension| {
                    page.child(
                        div()
                            .px_4()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(strings::OTHER_APP.replace("{extension}", &extension)),
                    )
                })
            })
            .when_some(self.error.clone(), |page, error| {
                page.child(
                    div()
                        .px_4()
                        .pt_2()
                        .text_xs()
                        .text_color(theme.colors.destructive)
                        .child(error),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn copies_of_one_name_do_not_overwrite_each_other() {
        let first = write_copy("a.pdf", b"one").unwrap();
        let second = write_copy("a.pdf", b"two").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(first.file_name(), second.file_name());
        for copy in [first, second] {
            std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
        }
    }
}
