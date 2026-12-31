//! The panel on recorded files, for pictures. Nothing here comes from a real project.

use gpui_kit::*;
use serde_json::json;

use super::diff::DiffPanel;
use super::diff::view::DiffOptions;
use super::files::FileExplorer;
use super::{PanelView, file};
use crate::screens::thread::page::{PanelTab, ThreadContext};
use crate::shell::route::Route;

/// What the panel of a picture has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// No tab yet.
    Empty,
    Diff,
    /// Two columns with the changed files beside them, over the whole window.
    SplitDiff,
    Files,
    Text,
    Table,
    Notebook,
    Picture,
    Document,
    Terminal,
}

const PATCH: &str = include_str!("diff/fixture.patch");

/// The panel at the right of an empty chat.
struct Stage(Entity<PanelView>);

impl Render for Stage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .justify_end()
            .bg(crate::theme::Theme::installed(cx).colors.background)
            .child(self.0.clone())
    }
}

pub fn panel(shown: Shown, window: &mut Window, cx: &mut App) -> AnyView {
    let context = cx.new(|cx| ThreadContext::new(&Route::parse("/recorded/thread"), cx));
    let panel = cx.new(|cx| PanelView::new(context.clone(), window, cx));
    panel.update(cx, |panel, cx| {
        panel.tabs.open = true;
        panel.tabs.maximized = shown == Shown::SplitDiff;
        let (path, bytes): (&str, &[u8]) = match shown {
            Shown::Empty => return,
            Shown::Terminal => {
                let view = crate::screens::thread::terminal::recorded(&context, cx);
                panel.others.retain(|(tab, _)| *tab != PanelTab::Terminal);
                panel.others.push((PanelTab::Terminal, view));
                panel.tabs.show(PanelTab::Terminal);
                return;
            }
            Shown::Diff | Shown::SplitDiff => {
                let options = DiffOptions {
                    split: shown == Shown::SplitDiff,
                    wrap: true,
                    hide_tests: false,
                    collapsed: false,
                };
                let diff = cx.new(|cx| {
                    let mut diff = DiffPanel::new(context, window, cx);
                    diff.show_recorded(PATCH, options, cx);
                    diff
                });
                panel.changes = Some(diff.into());
                panel.tabs.show(PanelTab::Files);
                panel.tabs.show(PanelTab::Changes);
                return;
            }
            Shown::Files => {
                let files = cx.new(|cx| {
                    let mut files = FileExplorer::new(context, window, cx);
                    files.show_recorded(&folders(), cx);
                    files
                });
                panel.files = Some(files.into());
                panel.tabs.show(PanelTab::Files);
                return;
            }
            Shown::Text => ("src/cart/total.rs", include_bytes!("file/save.rs")),
            Shown::Table => (
                "reports/shops.csv",
                include_bytes!("file/table/fixture.csv"),
            ),
            Shown::Notebook => (
                "reports/sales.ipynb",
                include_bytes!("file/table/fixture.ipynb"),
            ),
            Shown::Picture => (
                "assets/banner.png",
                include_bytes!("file/media/fixture.png"),
            ),
            Shown::Document => ("docs/contract.pdf", b"%PDF-1.7 recorded"),
        };
        let view = file::open(&context, path, None, window, cx);
        view.update(cx, |view, cx| {
            view.show_recorded(bytes.to_vec(), window, cx);
        });
        panel.open_files.push((path.to_owned(), view));
        panel.tabs.show(PanelTab::Files);
        panel.tabs.show(PanelTab::File {
            path: path.to_owned(),
            line: None,
        });
    });
    cx.new(|_| Stage(panel)).into()
}

fn folders() -> [(&'static str, serde_json::Value); 3] {
    let entries = |entries: &[(&str, &str)]| {
        let entries: Vec<_> = entries
            .iter()
            .map(|(path, kind)| json!({ "path": path, "kind": kind }))
            .collect();
        json!({ "entries": entries, "truncated": false })
    };
    [
        (
            "",
            entries(&[
                ("docs", "directory"),
                ("src", "directory"),
                ("tests", "directory"),
                ("Cargo.toml", "file"),
                ("README.md", "file"),
            ]),
        ),
        (
            "src",
            entries(&[
                ("src/cart", "directory"),
                ("src/lib.rs", "file"),
                ("src/main.rs", "file"),
            ]),
        ),
        (
            "src/cart",
            entries(&[("src/cart/mod.rs", "file"), ("src/cart/total.rs", "file")]),
        ),
    ]
}
