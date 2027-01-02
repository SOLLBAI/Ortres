//! Jupyter notebooks: the cells and the outputs saved with them. Nothing is ever run
//! (`apps/web/src/components/files/NotebookViewer.tsx`).

use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::command_output::{normalize_terminal_output, terminal_output_plain_text};
use ortres_shared::relay_jwt::base64url_decode;
use serde_json::Value;

use super::strings;
use crate::screens::thread::panel::shared::{code_font, count_label, message, size_label};
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};

const MOST_BYTES: usize = 8 * 1024 * 1024;
const MOST_CELLS: usize = 500;
/// A longer text is cut on screen; one cell is laid out at once.
const LONGEST_TEXT: usize = 20_000;
const IMAGES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const WIDEST_IMAGE: f32 = 640.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    Markdown,
    Code,
    Raw,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Text(SharedString),
    Error(SharedString),
    Image(Arc<Image>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub kind: CellKind,
    pub source: SharedString,
    pub outputs: Vec<Output>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notebook {
    pub language: String,
    pub cells: Vec<Cell>,
    pub bytes: usize,
}

/// A text of a notebook is one string or a list of its lines.
fn joined(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(lines) => lines.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

fn shown(text: &str) -> SharedString {
    let text = text.trim_end_matches('\n');
    match text.char_indices().nth(LONGEST_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]).into(),
        None => text.to_owned().into(),
    }
}

fn image(data: &Value) -> Option<Arc<Image>> {
    IMAGES.iter().find_map(|mime| {
        let text = joined(data.get(mime)?)?;
        let text: String = text
            .chars()
            .filter(|character| !character.is_whitespace())
            .map(|character| match character {
                '+' => '-',
                '/' => '_',
                other => other,
            })
            .collect();
        let format = ImageFormat::from_mime_type(mime)?;
        let bytes = base64url_decode(&text).filter(|bytes| !bytes.is_empty())?;
        Some(Arc::new(Image::from_bytes(format, bytes)))
    })
}

fn output(value: &Value) -> Option<Output> {
    // Saved streams and tracebacks carry terminal control codes; normalize them like live output.
    let normalized =
        |text: &str| terminal_output_plain_text(&normalize_terminal_output(text, LONGEST_TEXT).0);
    if value["output_type"] == "error" {
        let traceback = value["traceback"].as_array().map(|lines| {
            let lines: Vec<&str> = lines.iter().filter_map(Value::as_str).collect();
            lines.join("\n")
        });
        let text = traceback
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| {
                let part = |key: &str| value[key].as_str().unwrap_or_default();
                format!("{}: {}", part("ename"), part("evalue"))
            });
        return Some(Output::Error(shown(&normalized(&text))));
    }
    if let Some(image) = image(&value["data"]) {
        return Some(Output::Image(image));
    }
    let text = joined(&value["text"]).or_else(|| joined(&value["data"]["text/plain"]))?;
    Some(Output::Text(shown(&normalized(&text))))
}

impl Notebook {
    /// `None` when the text is no notebook of version 4, or too large for one.
    pub fn read(text: &str) -> Option<Self> {
        if text.len() > MOST_BYTES {
            return None;
        }
        let notebook: Value = serde_json::from_str(text).ok()?;
        let cells = notebook["cells"].as_array()?;
        if notebook["nbformat"] != 4 || cells.len() > MOST_CELLS {
            return None;
        }
        let cells = cells.iter().filter_map(|cell| {
            Some(Cell {
                kind: match cell["cell_type"].as_str()? {
                    "markdown" => CellKind::Markdown,
                    "code" => CellKind::Code,
                    _ => CellKind::Raw,
                },
                source: shown(&joined(&cell["source"])?),
                outputs: cell["outputs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(output)
                    .collect(),
            })
        });
        Some(Self {
            language: notebook["metadata"]["language_info"]["name"]
                .as_str()
                .unwrap_or("text")
                .to_owned(),
            cells: cells.collect(),
            bytes: text.len(),
        })
    }
}

pub struct NotebookView {
    notebook: Arc<Notebook>,
    list: ListState,
    focus: FocusHandle,
}

impl NotebookView {
    pub fn new(notebook: Arc<Notebook>, cx: &mut Context<Self>) -> Self {
        Self {
            list: ListState::new(notebook.cells.len(), ListAlignment::Top, px(600.)),
            notebook,
            focus: cx.focus_handle(),
        }
    }

    pub fn notebook(&self) -> &Notebook {
        &self.notebook
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let by = match event.keystroke.key.as_str() {
            "down" => 40.,
            "up" => -40.,
            "pagedown" | "space" => 480.,
            "pageup" => -480.,
            _ => return,
        };
        self.list.scroll_by(px(by));
        cx.stop_propagation();
        cx.notify();
    }

    fn cell(&self, index: usize, cx: &App) -> AnyElement {
        let theme = Theme::installed(cx);
        let Some(cell) = self.notebook.cells.get(index) else {
            return div().into_any_element();
        };
        let kind = match cell.kind {
            CellKind::Markdown => "markdown",
            CellKind::Code => self.notebook.language.as_str(),
            CellKind::Raw => "raw",
        };
        let font = code_font(cx);
        let edge = theme.colors.border.opacity(0.6);
        let code = |text: SharedString| {
            div()
                .w_full()
                .min_w_0()
                .p_4()
                .font_family(font.clone())
                .text_size(theme.typography.code_size)
                .text_color(theme.colors.foreground)
                .child(text)
        };
        let source = match cell.kind {
            CellKind::Markdown => div().px_4().py_3().text_sm().child(markdown_view(
                ("notebook-cell", index),
                cell.source.clone(),
                MarkdownOptions::default(),
            )),
            _ => code(cell.source.clone()),
        };
        let outputs = cell.outputs.iter().map(|output| match output {
            Output::Text(text) | Output::Error(text) => code(text.clone()).text_xs(),
            Output::Image(image) => div().p_4().child(
                img(image.clone())
                    .max_w(px(WIDEST_IMAGE))
                    .max_w_full()
                    .object_fit(ObjectFit::ScaleDown),
            ),
        });
        div()
            .w_full()
            .px_5()
            .pt_5()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(896.))
                    .overflow_hidden()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(edge)
                    .child(
                        div()
                            .px_3()
                            .py_1p5()
                            .border_b_1()
                            .border_color(edge)
                            .bg(theme.colors.muted.opacity(0.3))
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(format!("{kind} · {}", index + 1)),
                    )
                    .child(source)
                    .when(!cell.outputs.is_empty(), |cell| {
                        cell.child(div().border_t_1().border_color(edge).children(outputs))
                    }),
            )
            .into_any_element()
    }
}

impl Render for NotebookView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.notebook.cells.is_empty() {
            return message(
                "notebook-empty",
                strings::EMPTY_NOTEBOOK,
                Theme::installed(cx),
            );
        }
        let theme = Theme::installed(cx).clone();
        let summary = strings::CELLS
            .replace("{count}", &count_label(self.notebook.cells.len()))
            .replace("{language}", &self.notebook.language)
            .replace("{size}", &size_label(self.notebook.bytes));
        div()
            .id("notebook")
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(summary),
            )
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.colors.warning.opacity(0.2))
                    .bg(theme.colors.warning_surface)
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.warning_foreground)
                    .child(strings::SAVED_OUTPUTS),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(|this, index, _, cx| this.cell(index, cx)),
                        )
                        .size_full()
                        .min_h(crate::ui::LEAST_LIST_HEIGHT),
                    )
                    .vertical_scrollbar(&self.list),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    const NOTEBOOK: &str = include_str!("fixture.ipynb");

    #[test]
    fn reads_the_cells_and_their_saved_outputs() {
        let notebook = Notebook::read(NOTEBOOK).unwrap();
        assert_eq!(notebook.language, "python");
        let kinds: Vec<CellKind> = notebook.cells.iter().map(|cell| cell.kind).collect();
        assert_eq!(
            kinds,
            [
                CellKind::Markdown,
                CellKind::Code,
                CellKind::Code,
                CellKind::Raw
            ]
        );
        let code = &notebook.cells[1];
        assert_eq!(code.source.as_ref(), "total = 2 + 3\nprint(total)");
        assert_eq!(code.outputs[0], Output::Text("5".into()));
        assert!(matches!(&code.outputs[1], Output::Image(image)
            if image.bytes().starts_with(b"\x89PNG")));
        assert_eq!(
            notebook.cells[2].outputs,
            [Output::Error("ZeroDivisionError: division by zero".into())]
        );
    }

    #[test]
    fn saved_output_keeps_only_the_final_text_without_terminal_codes() {
        let notebook = serde_json::json!({
            "nbformat": 4,
            "cells": [{
                "cell_type": "code",
                "source": "x",
                "outputs": [
                    { "output_type": "stream", "name": "stdout", "text": "10%\r20%\r100%\n" },
                    { "output_type": "stream", "name": "stdout", "text": "junk\r\u{1b}[2Kfinal\n" },
                    { "output_type": "stream", "name": "stdout", "text": "abc\u{8}\u{8}XY\n" },
                    { "output_type": "stream", "name": "stdout",
                      "text": "\u{1b}]0;title\u{7}\u{1b}[0mred\u{1b}[0m\n" }
                ]
            }]
        });
        let notebook = Notebook::read(&notebook.to_string()).unwrap();
        assert_eq!(
            notebook.cells[0].outputs,
            [
                Output::Text("100%".into()),
                Output::Text("final".into()),
                Output::Text("aXY".into()),
                Output::Text("red".into()),
            ]
        );
    }

    #[test]
    fn refuses_what_is_no_notebook() {
        for text in ["", "{}", r#"{"nbformat":3,"cells":[]}"#] {
            assert_eq!(Notebook::read(text), None, "{text}");
        }
        assert!(Notebook::read(r#"{"nbformat":4,"cells":[]}"#).is_some());
    }
}
