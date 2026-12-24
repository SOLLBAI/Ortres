//! The unified pipelines of `packages/shared/src/markdownPipeline.ts`: the parser, the remark
//! plugins in the order of their list, `remark-rehype` and the rehype plugins.

use super::html_parser::rehype_raw;
use super::mdast_to_hast::remark_rehype;
use super::script_punctuation::{
    remark_assistant_insights, remark_end_autolinks_at_script_punctuation,
    remark_link_absolute_file_paths, remark_normalize_links_and_tag_inline_code,
    remark_preserve_code_meta,
};
use super::{
    CHAT_MARKDOWN_REMARK_PLUGINS, MarkdownAstNode, RemarkPlugin, chat_markdown_rehype_plugins,
    remark_break_around_image_lines, remark_keep_autolink_suffixes, script_punctuation,
};
use crate::codex_markdown_directives::remark_codex_directives;
use crate::markdown_file_links::absolute_file_path_matches;
use crate::markdown_github_alerts::remark_github_alerts;
use crate::markdown_hast::MarkdownImageHastNode;
use crate::markdown_leading_whitespace::keep_leading_whitespace;
use crate::markdown_list_indentation::{ListRecovery, remark_normalize_list_item_indentation};
use crate::markdown_ordered_list_numbers::keep_ordered_list_numbers;
use crate::micromark::{ParseOptions, WindowsPaths, from_markdown};

/// `unified().use(remarkParse).use(plugins)`.
#[derive(Debug, Clone, Default)]
pub struct MarkdownProcessor {
    plugins: Vec<RemarkPlugin>,
}

impl MarkdownProcessor {
    /// A plugin listed twice runs at its first place, with the later options.
    pub fn new(plugins: impl IntoIterator<Item = RemarkPlugin>) -> Self {
        let mut used: Vec<RemarkPlugin> = Vec::new();
        for plugin in plugins {
            let kind = std::mem::discriminant(&plugin);
            let earlier = used
                .iter_mut()
                .find(|earlier| std::mem::discriminant(*earlier) == kind);
            match earlier {
                None => used.push(plugin),
                Some(_) if plugin == (RemarkPlugin::Gfm { single_tilde: None }) => {}
                Some(earlier) => *earlier = plugin,
            }
        }
        Self { plugins: used }
    }

    fn has(&self, plugin: RemarkPlugin) -> bool {
        self.plugins.contains(&plugin)
    }

    fn parse_options(&self) -> ParseOptions {
        let mut options = ParseOptions {
            codex_directives: self.has(RemarkPlugin::CodexDirectives),
            ..ParseOptions::default()
        };
        for plugin in &self.plugins {
            match plugin {
                RemarkPlugin::Gfm { single_tilde } => {
                    options.gfm = true;
                    options.single_tilde = single_tilde.unwrap_or(true);
                }
                RemarkPlugin::KeepWindowsPaths => options.windows_paths = WindowsPaths::Keep,
                _ => {}
            }
        }
        options
    }

    pub fn parse(&self, markdown: &str) -> MarkdownAstNode {
        from_markdown(markdown, self.parse_options())
    }

    /// `runSync`; `source` is its file, empty where the TypeScript passes none.
    pub fn run(&self, tree: &mut MarkdownAstNode, source: &str) {
        let parse = |markdown: &str| self.parse(markdown);
        for plugin in &self.plugins {
            match plugin {
                RemarkPlugin::Gfm { .. }
                | RemarkPlugin::KeepWindowsPaths
                | RemarkPlugin::EnableLeadingWhitespace
                | RemarkPlugin::EnableOrderedListNumbers => {}
                RemarkPlugin::EndAutolinksAtScriptPunctuation => {
                    remark_end_autolinks_at_script_punctuation(&parse, tree, source);
                }
                RemarkPlugin::KeepAutolinkSuffixes => remark_keep_autolink_suffixes(tree, source),
                RemarkPlugin::KeepLeadingWhitespace => {
                    if self.has(RemarkPlugin::EnableLeadingWhitespace) {
                        keep_leading_whitespace(tree, source, 0);
                    }
                }
                RemarkPlugin::LinkAbsoluteFilePaths => {
                    remark_link_absolute_file_paths(&absolute_file_path_matches, tree);
                }
                RemarkPlugin::GithubAlerts => remark_github_alerts(tree),
                RemarkPlugin::KeepOrderedListNumbers => {
                    if self.has(RemarkPlugin::EnableOrderedListNumbers) {
                        let source: Vec<u16> = source.encode_utf16().collect();
                        keep_ordered_list_numbers(tree, &source);
                    }
                }
                RemarkPlugin::NormalizeListItemIndentation => {
                    let recovery = ListRecovery {
                        parse: &parse,
                        keeps_ordered_list_numbers: self
                            .has(RemarkPlugin::EnableOrderedListNumbers),
                        keeps_leading_whitespace: self.has(RemarkPlugin::EnableLeadingWhitespace),
                    };
                    remark_normalize_list_item_indentation(tree, source, &recovery);
                }
                RemarkPlugin::CodexDirectives => remark_codex_directives(tree, source),
                RemarkPlugin::BreakAroundImageLines => remark_break_around_image_lines(tree),
                RemarkPlugin::Breaks => remark_breaks(tree),
                RemarkPlugin::PreserveCodeMeta => remark_preserve_code_meta(tree),
                RemarkPlugin::NormalizeLinksAndTagInlineCode => {
                    remark_normalize_links_and_tag_inline_code(tree);
                }
                RemarkPlugin::AssistantInsights => remark_assistant_insights(&parse, tree, source),
            }
        }
    }

    /// Markdown to the sanitized HTML tree the chat renders.
    pub fn render(&self, markdown: &str, source: &str) -> MarkdownImageHastNode {
        let mut tree = self.parse(markdown);
        self.run(&mut tree, source);
        chat_markdown_rehype_plugins(remark_rehype(&tree), |tree| rehype_raw(tree, source))
    }
}

/// `remark-breaks` 4.0.0 (`mdast-util-newline-to-break`): a line ending in text is a line break.
pub fn remark_breaks(node: &mut MarkdownAstNode) {
    let Some(children) = node.children.take() else {
        return;
    };
    let mut broken = Vec::with_capacity(children.len());
    for mut child in children {
        remark_breaks(&mut child);
        match child.text_value() {
            Some(value) if value.contains(['\r', '\n']) => push_broken_lines(value, &mut broken),
            _ => broken.push(child),
        }
    }
    node.children = Some(broken);
}

fn push_broken_lines(value: &str, nodes: &mut Vec<MarkdownAstNode>) {
    let mut rest = value;
    loop {
        let ending = rest.find(['\r', '\n']);
        let (line, after) = rest.split_at(ending.unwrap_or(rest.len()));
        if !line.is_empty() {
            nodes.push(MarkdownAstNode {
                node_type: "text".to_owned(),
                value: Some(line.to_owned()),
                ..MarkdownAstNode::default()
            });
        }
        if ending.is_none() {
            return;
        }
        nodes.push(MarkdownAstNode {
            node_type: "break".to_owned(),
            ..MarkdownAstNode::default()
        });
        rest = after
            .strip_prefix("\r\n")
            .unwrap_or_else(|| after.get(1..).unwrap_or_default());
    }
}

/// `chatMarkdownImageSources`
pub fn chat_markdown_image_sources(markdown: &str) -> Vec<String> {
    let processor = MarkdownProcessor::new(CHAT_MARKDOWN_REMARK_PLUGINS);
    let render = |markdown: &str| processor.render(markdown, "");
    script_punctuation::chat_markdown_image_sources(&render, markdown)
}

/// `decodeMarkdownLinkEscapes`
pub fn decode_markdown_link_escapes(href: &str) -> String {
    let processor = MarkdownProcessor::new([RemarkPlugin::KeepWindowsPaths]);
    let parse = |markdown: &str| processor.parse(markdown);
    script_punctuation::decode_markdown_link_escapes(&parse, href)
}
