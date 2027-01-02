//! Chat Markdown for `ortres-app`, built on gpui-base's `TextView::markdown` (markdown-rs GFM
//! tables, task lists, footnotes and streaming). GitHub alerts use `block_surface`; links and
//! citation chips reuse the shared link helpers; [`syntax`] colours fenced code.

pub mod chips;
pub mod code_block;
pub mod images;
pub mod links;
mod preview;
pub mod syntax;

use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::markdown_ast::Node as MdastNode;
use gpui_kit::base::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
    TextViewDefaults, TextViewStyle,
};
use gpui_kit::base::{Theme, ThemeAppearance};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::*;

use ortres_shared::markdown_file_links::is_markdown_file_link_label;

use crate::ui::Control as _;
use crate::ui::{Button, ButtonSize, ButtonVariant};

pub use code_block::{
    code_block_copy_payload, code_block_heading, create_highlight_cache_key,
    extract_fence_language, extract_fence_title, highlighter_language_of,
    serialize_code_block_to_markdown, wrap_inline_code,
};
pub use links::{
    FileCopyMenuItem, FileLinkMeta, FilePrimaryActions, MarkdownLinkKind,
    can_use_file_shell_actions, classify_markdown_link, file_copy_menu_items,
    has_file_primary_action, resolve_file_link_meta, should_use_browser_primary_action,
};

pub type MarkdownActionHandler = Arc<dyn Fn(MarkdownLinkKind, &mut Window, &mut App) + Send + Sync>;

/// Everything a chat Markdown view reads from its thread and the actions it triggers.
#[derive(Clone, Default)]
pub struct MarkdownOptions {
    pub cwd: Option<String>,
    pub base_dir: Option<String>,
    /// The thread whose files a message's pictures are.
    pub thread_id: Option<String>,
    pub local_hostname: Option<String>,
    /// Called when a link is chosen. Without it external links open in the system browser.
    pub on_link_click: Option<MarkdownActionHandler>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChipData {
    /// The author's own words, when they say something else than the file's name.
    written: Option<String>,
    label: String,
    href: String,
    action: MarkdownLinkKind,
    id: usize,
}

struct LinkChipPlugin {
    options: MarkdownOptions,
}

impl MarkdownPlugin for LinkChipPlugin {
    fn name(&self) -> &str {
        "ortres-link"
    }

    fn parse(&self, node: &MdastNode, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let MdastNode::Link(link) = node else {
            return None;
        };
        let action = classify_markdown_link(
            &link.url,
            self.options.cwd.as_deref(),
            self.options.base_dir.as_deref(),
            self.options.local_hostname.as_deref(),
        );
        match action {
            MarkdownLinkKind::File(_)
            | MarkdownLinkKind::Thread(_)
            | MarkdownLinkKind::Citation(_) => {}
            _ => return None,
        }
        let written = link
            .children
            .iter()
            .map(ToString::to_string)
            .collect::<String>();
        let label = action.label(&written);
        let href = link.url.clone();
        let markdown = format!("[{written}]({href})");
        let written = (matches!(action, MarkdownLinkKind::File(_))
            && !is_markdown_file_link_label(&written, &href))
        .then_some(written);
        let text = match &written {
            Some(written) => format!("{written} {label}"),
            None => label.clone(),
        };
        let data = ChipData {
            written,
            label,
            href,
            action,
            id: cx.offset(),
        };
        Some(
            MarkdownNode::new(self.name(), data)
                .text(text)
                .markdown(markdown),
        )
    }

    fn render(&self, node: &MarkdownNode, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(data) = node.data::<ChipData>() else {
            return div().child(node.as_text().to_owned()).into_any_element();
        };
        let colors = Theme::global(cx).tokens.colors;
        let on_click = self.options.on_link_click.clone();
        let action = data.action.clone();
        let label = data.label.clone();
        let id = data.id;
        let href = data.href.clone();
        let chip = div()
            .id(gpui_kit::ElementId::Name(
                format!("ortres-markdown-chip-{id}").into(),
            ))
            .control(Role::Link, label.clone(), cx)
            .px_1()
            .rounded_md()
            .bg(colors.secondary)
            .text_color(colors.secondary_foreground)
            .on_click(move |_event, window, cx| {
                if let Some(on_click) = &on_click {
                    on_click(action.clone(), window, cx);
                } else if let MarkdownLinkKind::External(href) = &action {
                    cx.open_url(href);
                }
            })
            .child(label)
            .tooltip(move |window, cx| crate::ui::Tooltip::new(href.clone()).build(window, cx));
        div()
            .flex()
            .gap_1()
            .children(data.written.clone())
            .child(chip)
            .into_any_element()
    }
}

impl LinkChipPlugin {
    fn with_options(options: MarkdownOptions) -> Self {
        Self { options }
    }
}

/// `GITHUB_ALERT_PRESENTATIONS` from `apps/web/src/components/ChatMarkdown.tsx`.
const GITHUB_ALERTS: [(&str, &str, AssetIcon); 6] = [
    ("insight", "Insight", AssetIcon::Star),
    ("note", "Note", AssetIcon::Info),
    ("tip", "Tip", AssetIcon::Lightbulb),
    ("important", "Important", AssetIcon::MessageSquareWarning),
    ("warning", "Warning", AssetIcon::TriangleAlert),
    ("caution", "Caution", AssetIcon::OctagonAlert),
];

/// Markdown extensions shared by chat messages: no raw HTML from the model, GitHub alert
/// containers, and chips for file, thread and assistant citation links.
pub fn markdown_extensions(options: MarkdownOptions) -> MarkdownExtensions {
    let mut extensions = MarkdownExtensions::default().raw_html(false);
    for (name, title, icon) in GITHUB_ALERTS {
        extensions = extensions.block_surface(name, move |_window, cx| {
            let (border, color) =
                crate::theme::github_alert_colors(crate::theme::Theme::installed(cx), name);
            div().border_l_2().border_color(border).pl_3().py_1().child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .child(Icon::new(icon).text_color(color))
                    .child(title),
            )
        });
    }
    extensions.plugin(LinkChipPlugin::with_options(options));
    extensions.plugin(preview::MarkdownPreviewPlugin);
    extensions

/// Gives every Markdown view the web's look. Call after each change of the kit's theme,
/// which installs a look of its own.
pub fn install_defaults(cx: &mut App) {
    let theme = Theme::global(cx);
    let colors = theme.tokens.colors;
    // `.chat-markdown table`: rules between the rows and nothing else.
    let table = StyleRefinement::default()
        .border_0()
        .bg(transparent_black());
    let head = StyleRefinement::default()
        .bg(transparent_black())
        .font_weight(FontWeight::SEMIBOLD);
    let mut cell = StyleRefinement::default().pl_0().pr_3().py(px(7.2));
    cell.border_color = Some(transparent_black());
    let style = TextViewStyle::from_theme(&theme)
        .with_code_background(colors.muted)
        .with_table(table)
        .with_table_head(head)
        .with_table_cell(cell)
        .with_inline_code(HighlightStyle {
            background_color: Some(colors.foreground.opacity(0.1)),
            ..Default::default()
        });
    // In place of the kit's own highlighter, whose colours are not the web's.
    let dark = theme.appearance == ThemeAppearance::Dark;
    let colours = syntax::Syntax::installed(cx, |cx| {
        // The views keep their colours until the highlighter is a new one.
        install_defaults(cx);
        cx.refresh_windows();
    });
    TextViewDefaults::global(cx)
        .with_style(style)
        .with_code_block_highlighter(move |block| {
            let language = block.lang().unwrap_or_default();
            colours.spans(&language, &block.code(), dark).to_vec()
        })
        .with_inherit_text_color(true)
        .install(cx);
}

/// A chat Markdown view. Mermaid shows its source.
pub fn markdown_view(
    id: impl Into<ElementId>,
    source: impl Into<SharedString>,
    options: MarkdownOptions,
) -> TextView {
    let extensions = markdown_extensions(options.clone());
    chat_markdown(TextView::markdown(id, source), extensions, options)
}

/// Gives a view that holds its own text state the look and links of [`markdown_view`]. The text
/// is parsed again for each new value of `markdown_extensions`, so share a clone between frames.
pub fn chat_markdown(
    view: TextView,
    extensions: MarkdownExtensions,
    link_options: MarkdownOptions,
) -> TextView {
    let thread = link_options.thread_id.clone();
    let workspace = link_options.cwd.clone();
    view.markdown_extensions(extensions)
        .image_source(move |url| images::source(url, thread.as_deref(), workspace.as_deref()))
        .code_block_actions(|block, _window, cx| {
            let colors = Theme::global(cx).tokens.colors;
            let language = block.lang();
            let meta = block.meta();
            let heading = code_block_heading(language.as_deref(), meta.as_deref());
            let copied = code_block_copy_payload(&block.code()).to_owned();
            div()
                .flex()
                .items_center()
                .gap_1()
                // The kit paints a backing behind this, so the name keeps off its edge.
                .pl_2()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(heading)
                .child(
                    Button::new("copy-code")
                        .icon(IconName::Copy)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .tooltip("Copy code")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                        }),
                )
        })
        .on_link_click(move |url, _event, window, cx| {
            let action = classify_markdown_link(
                url.as_ref(),
                link_options.cwd.as_deref(),
                link_options.base_dir.as_deref(),
                link_options.local_hostname.as_deref(),
            );
            let external = match &action {
                MarkdownLinkKind::External(href) => Some(href.clone()),
                _ => None,
            };
            if let Some(on_link_click) = &link_options.on_link_click {
                on_link_click(action, window, cx);
            } else if let Some(href) = external {
                cx.open_url(&href);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn mermaid_fences_keep_their_source_and_language() {
        let heading = code_block_heading(Some("mermaid"), None);
        assert_eq!(heading, "mermaid");
        let source = "graph TD\n  A --> B\n";
        assert_eq!(
            serialize_code_block_to_markdown(source, Some("mermaid")),
            "```mermaid\ngraph TD\n  A --> B\n```\n\n"
        );
    }
}
