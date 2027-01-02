//! `md` / `markdown` fenced blocks can be read as formatted Markdown or as their source.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{LazyLock, Mutex, PoisonError};

use gpui_kit::base::markdown_ast::Node as MdastNode;
use gpui_kit::base::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
};
use gpui_kit::base::Theme;
use gpui_kit::component::IconName;
use gpui_kit::*;

use super::code_block::{code_block_copy_payload, code_block_heading};
use crate::ui::{Button, ButtonSize, ButtonVariant};

static PREVIEWING: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Clone)]
struct PreviewCode {
    code: String,
    key: String,
    id: u64,
    lang: Option<String>,
    meta: Option<String>,
}

fn key_of(code: &str) -> String {
    code.to_owned()
}

fn id_of(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

fn is_previewing(key: &str) -> bool {
    PREVIEWING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(key)
}

fn toggle(key: &str) {
    let mut previewing = PREVIEWING.lock().unwrap_or_else(PoisonError::into_inner);
    if !previewing.insert(key.to_owned()) {
        previewing.remove(key);
    }
}

fn fenced_source(language: Option<&str>, code: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for character in code.chars() {
        if character == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let fence = "`".repeat(longest.max(2) + 1);
    let language = language.unwrap_or("text");
    format!("{fence}{language}\n{code}\n{fence}")
}

pub(super) struct MarkdownPreviewPlugin;

impl MarkdownPlugin for MarkdownPreviewPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "ortres-markdown-preview"
    }

    fn parse(
        &self,
        node: &MdastNode,
        _cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let MdastNode::Code(code) = node else {
            return None;
        };
        let language = code.lang.as_deref().unwrap_or_default().trim();
        if !language.eq_ignore_ascii_case("md") && !language.eq_ignore_ascii_case("markdown") {
            return None;
        }
        let key = key_of(&code.value);
        Some(
            MarkdownNode::new(
                self.name(),
                PreviewCode {
                    id: id_of(&key),
                    code: code.value.clone(),
                    key,
                    lang: Some(language.to_owned()),
                    meta: code.meta.clone(),
                },
            )
            .text(code.value.clone()),
        )
    }

    fn render(&self, node: &MarkdownNode, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(data) = node.data::<PreviewCode>() else {
            return div().child(node.as_text().to_owned()).into_any_element();
        };
        let colors = Theme::global(cx).tokens.colors;
        let previewing = is_previewing(&data.key);
        let heading = code_block_heading(data.lang.as_deref(), data.meta.as_deref());
        let copied = code_block_copy_payload(&data.code).to_owned();
        let toggle_key = data.key.clone();
        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .pl_2()
            .text_xs()
            .text_color(colors.muted_foreground)
            .child(heading)
            .child(
                Button::new(format!("md-preview-toggle-{}", data.id))
                    .label(if previewing { "Source" } else { "Preview" })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(move |_, _, cx| {
                        toggle(&toggle_key);
                        cx.refresh_windows();
                    }),
            )
            .child(
                Button::new("copy-code")
                    .icon(IconName::Copy)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconXs)
                    .tooltip("Copy code")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                    }),
            );
        let body = if previewing {
            div()
                .flex()
                .flex_col()
                .child(
                    TextView::markdown(
                        ElementId::Name(format!("md-preview-body-{}", data.id).into()),
                        data.code.clone(),
                    )
                    .markdown_extensions(MarkdownExtensions::default().raw_html(false)),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .child(
                    TextView::markdown(
                        ElementId::Name(format!("md-source-body-{}", data.id).into()),
                        fenced_source(data.lang.as_deref(), &data.code),
                    )
                    .markdown_extensions(MarkdownExtensions::default().raw_html(false)),
                )
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(header)
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fence_holds_more_backticks_than_the_document() {
        assert_eq!(
            fenced_source(Some("md"), "## Heading\n\n- item"),
            "```md\n## Heading\n\n- item\n```"
        );
        assert_eq!(
            fenced_source(Some("md"), "``inline``"),
            "```md\n``inline``\n```"
        );
    }

    #[test]
    fn toggling_remembers_the_preview_state_for_a_block() {
        let key = key_of("## unique block for toggle test");
        assert!(!is_previewing(&key));
        toggle(&key);
        assert!(is_previewing(&key));
        toggle(&key);
        assert!(!is_previewing(&key));
    }
}
