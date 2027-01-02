//! Renders supported team workflow fences inside the message that contains them.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use super::super::canvas::chat_preview::Flowchart;
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view, serialize_code_block_to_markdown};
use crate::ui::{SegmentedTab, SegmentedTabs};
use gpui_kit::base::markdown_ast::Node as MdastNode;
use gpui_kit::base::text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin};
use gpui_kit::*;

const BLOCK_NAME: &str = "team-workflow";

pub(super) struct WorkflowBlock {
    pub message: SharedString,
}

struct Diagram {
    source: SharedString,
    graph: Arc<Flowchart>,
    revision: u64,
}

impl MarkdownPlugin for WorkflowBlock {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        BLOCK_NAME
    }

    fn parse(&self, node: &MdastNode, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let MdastNode::Code(code) = node else {
            return None;
        };
        if !code
            .lang
            .as_deref()
            .is_some_and(|lang| lang.eq_ignore_ascii_case("mermaid"))
        {
            return None;
        }
        let graph = Arc::new(Flowchart::parse(&code.value)?);
        let source = cx
            .node_source(node)
            .map(str::to_owned)
            .unwrap_or_else(|| serialize_code_block_to_markdown(&code.value, code.lang.as_deref()));
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        Some(
            MarkdownNode::new(
                self.name(),
                Diagram {
                    source: source.clone().into(),
                    graph,
                    revision: hasher.finish(),
                },
            )
            .text(code.value.clone())
            .markdown(source),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(diagram) = node.data::<Diagram>() else {
            return markdown_view(
                "workflow-source",
                node.as_markdown().to_owned(),
                MarkdownOptions::default(),
            )
            .into_any_element();
        };
        let offset = node.source_range().map_or(0, |range| range.start);
        let key = SharedString::from(format!(
            "{}-workflow-{offset}-{}",
            self.message, diagram.revision
        ));
        window
            .use_keyed_state(key, cx, |_, _| WorkflowPreview {
                graph: Arc::clone(&diagram.graph),
                source: diagram.source.clone(),
                code: false,
            })
            .into_any_element()
    }
}

struct WorkflowPreview {
    graph: Arc<Flowchart>,
    source: SharedString,
    code: bool,
}

impl Render for WorkflowPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        let view = cx.weak_entity();
        let tabs = SegmentedTabs::new(
            "team-workflow-display",
            vec![
                SegmentedTab::new("design", "Design"),
                SegmentedTab::new("code", "Code"),
            ],
            if self.code { "code" } else { "design" },
        )
        .fit(true)
        .compact()
        .aria_label("Workflow view")
        .on_change(move |mode, _, cx| {
            let _ = view.update(cx, |preview, cx| {
                preview.code = mode == "code";
                cx.notify();
            });
        });
        let contents = if self.code {
            div()
                .id("team-workflow-code")
                .test_support()
                .min_w_0()
                .w_full()
                .child(markdown_view(
                    "team-workflow-source",
                    self.source.clone(),
                    MarkdownOptions::default(),
                ))
                .into_any_element()
        } else {
            div()
                .id("workflow-canvas")
                .test_support()
                .child(self.graph.element(theme))
                .into_any_element()
        };
        div()
            .min_w_0()
            .w_full()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .justify_end()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted.opacity(0.5))
                    .p_1()
                    .child(tabs),
            )
            .child(contents)
    }
}
