//! The cases of `packages/shared/src/markdownPipeline.test.ts`, from Markdown text on. The line
//! above each test names the line of its case there.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::html_parser::rehype_raw;
use super::mdast_to_hast::remark_rehype;
use super::*;
use crate::js_text::js_trim;

const USER_PLUGINS: [RemarkPlugin; 2] = CHAT_USER_MARKDOWN_REMARK_PLUGINS;
const WITH_BREAKS: [RemarkPlugin; 14] = CHAT_MARKDOWN_REMARK_PLUGINS_WITH_BREAKS;

fn chat() -> MarkdownProcessor {
    MarkdownProcessor::new(CHAT_MARKDOWN_REMARK_PLUGINS)
}

fn insights() -> MarkdownProcessor {
    MarkdownProcessor::new([RemarkPlugin::AssistantInsights])
}

/// `processor.runSync(processor.parse(markdown), markdown)`
fn parsed(processor: &MarkdownProcessor, markdown: &str) -> MarkdownAstNode {
    let mut tree = processor.parse(markdown);
    processor.run(&mut tree, markdown);
    tree
}

fn value(node: impl serde::Serialize) -> Value {
    serde_json::to_value(node).unwrap()
}

fn children(node: &MarkdownAstNode) -> &[MarkdownAstNode] {
    node.children.as_deref().unwrap_or_default()
}

fn items<'a>(node: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    node[name].as_array().into_iter().flatten()
}

/// `toMatchObject`: objects may have more fields than expected, and arrays the same length.
fn matches_object(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected.iter().all(|(key, value)| {
            let actual = actual.get(key);
            actual.is_some_and(|actual| matches_object(actual, value))
        }),
        (Value::Array(actual), Value::Array(expected)) => {
            actual.len() == expected.len()
                && actual
                    .iter()
                    .zip(expected)
                    .all(|(actual, expected)| matches_object(actual, expected))
        }
        _ => actual == expected,
    }
}

#[track_caller]
fn assert_matches(actual: impl serde::Serialize, expected: &Value) {
    let actual = value(actual);
    assert!(
        matches_object(&actual, expected),
        "{actual:#}\ndoes not match\n{expected:#}"
    );
}

fn at(line: usize, column: usize, offset: usize) -> Value {
    json!({ "line": line, "column": column, "offset": offset })
}

fn shape(node: &MarkdownAstNode) -> String {
    let own = node.value.as_deref().unwrap_or_default();
    match node.node_type.as_str() {
        "text" => return own.to_owned(),
        "inlineCode" => return format!("`{own}`"),
        "code" => return format!("```{own}```"),
        _ => {}
    }
    let inner: String = children(node).iter().map(shape).collect();
    match node.node_type.as_str() {
        "link" => format!("[{inner}]({})", node.url.as_deref().unwrap()),
        "linkReference" => format!("[{inner}][{}]", node.rest["identifier"].as_str().unwrap()),
        "emphasis" => format!("*{inner}*"),
        "strong" => format!("**{inner}**"),
        "delete" => format!("~~{inner}~~"),
        _ => inner,
    }
}

fn link_target(url: &str) -> String {
    if url.to_ascii_lowercase().starts_with("www.") {
        format!("http://{url}")
    } else {
        url.to_owned()
    }
}

/// Each Markdown of line 63 and its shape, with the links written out.
const URL_BOUNDARIES: &[(&str, &str)] = &[
    (
        "*https://x.com/dimasike_*",
        "*[https://x.com/dimasike_](https://x.com/dimasike_)*",
    ),
    (
        "**https://x.com/dimasike_**",
        "**[https://x.com/dimasike_](https://x.com/dimasike_)**",
    ),
    (
        "_https://x.com/dimasike_",
        "*[https://x.com/dimasike](https://x.com/dimasike)*",
    ),
    (
        "__https://x.com/dimasike__",
        "**[https://x.com/dimasike](https://x.com/dimasike)**",
    ),
    (
        "~~https://example.com/name_~~",
        "~~[https://example.com/name_](https://example.com/name_)~~",
    ),
    (
        "~~https://example.com/name~~",
        "~~[https://example.com/name](https://example.com/name)~~",
    ),
    (
        "~https://example.com/name~",
        "~~[https://example.com/name](https://example.com/name)~~",
    ),
    (
        "*https://example.com/name~*",
        "*[https://example.com/name~](https://example.com/name~)*",
    ),
    (
        "_https://example.com/name~_",
        "*[https://example.com/name~](https://example.com/name~)*",
    ),
    (
        "[test](https://example.com/name~)",
        "[test](https://example.com/name~)",
    ),
    (
        "[https://x.com/a](https://x.com/a)~_",
        "[https://x.com/a](https://x.com/a)~_",
    ),
    (
        "<https://x.com/a>~_",
        "[https://x.com/a](https://x.com/a)~_",
    ),
    ("[test][ref]~_\n\n[ref]: https://x.com/a~_", "[test][ref]~_"),
    (
        "`https://example.com/name~_`",
        "`https://example.com/name~_`",
    ),
    (
        "```\nhttps://example.com/name~_\n```",
        "```https://example.com/name~_```",
    ),
    (
        "https\\://example.com/name~_",
        "[https://example.com/name~_](https://example.com/name~_)",
    ),
    (
        "https://example.com/name. _~",
        "[https://example.com/name](https://example.com/name). _~",
    ),
    ("Mail person@example.com_", "Mail person@example.com_"),
    (
        "Mail person@example.com ~_",
        "Mail [person@example.com](mailto:person@example.com) ~_",
    ),
    (
        "[test](https://x.com/dimasike_)",
        "[test](https://x.com/dimasike_)",
    ),
    (
        "[https://x.com/a](https://x.com/a)_",
        "[https://x.com/a](https://x.com/a)_",
    ),
    ("<https://x.com/a>_", "[https://x.com/a](https://x.com/a)_"),
    ("[test][ref]_\n\n[ref]: https://x.com/a_", "[test][ref]_"),
    ("`https://x.com/dimasike_`", "`https://x.com/dimasike_`"),
    (
        "```\nhttps://x.com/dimasike_\n```",
        "```https://x.com/dimasike_```",
    ),
    (
        "https://x.com/a. _",
        "[https://x.com/a](https://x.com/a). _",
    ),
    (
        "https\\://x.com/dimasike_",
        "[https://x.com/dimasike_](https://x.com/dimasike_)",
    ),
    (
        "https://x.com/a\\_",
        "[https://x.com/a\\_](https://x.com/a\\_)",
    ),
    (
        "https://x.com/a&#95;",
        "[https://x.com/a&#95](https://x.com/a&#95);",
    ),
    (
        "可以看了：**http://localhost:18780**（已重启）。",
        "可以看了：**[http://localhost:18780](http://localhost:18780)**（已重启）。",
    ),
    (
        "打开 http://localhost:18780，然后刷新",
        "打开 [http://localhost:18780](http://localhost:18780)，然后刷新",
    ),
    (
        "URL：https://example.com/a。下一句",
        "URL：[https://example.com/a](https://example.com/a)。下一句",
    ),
    (
        "（预览：http://localhost:18780）",
        "（预览：[http://localhost:18780](http://localhost:18780)）",
    ),
    (
        "能打开 http://localhost:3000？见 http://localhost:3001；「www.example.com」",
        "能打开 [http://localhost:3000](http://localhost:3000)？见 [http://localhost:3001](http://localhost:3001)；「[www.example.com](http://www.example.com)」",
    ),
    (
        "__http://localhost:18780__，*http://localhost:3000*，~~http://localhost:3001~~。",
        "**[http://localhost:18780](http://localhost:18780)**，*[http://localhost:3000](http://localhost:3000)*，~~[http://localhost:3001](http://localhost:3001)~~。",
    ),
    (
        "foo**http://localhost:18780**（bar）***http://localhost:3000***。",
        "foo**[http://localhost:18780](http://localhost:18780)**（bar）***[http://localhost:3000](http://localhost:3000)***。",
    ),
    (
        "http://a.com。http://b.com，www.c.com、person@example.com。",
        "[http://a.com](http://a.com)。[http://b.com](http://b.com)，[www.c.com](http://www.c.com)、[person@example.com](mailto:person@example.com)。",
    ),
    (
        "**http://localhost:18780**（重启）。 https://example.com/a。结束",
        "**[http://localhost:18780](http://localhost:18780)**（重启）。 [https://example.com/a](https://example.com/a)。结束",
    ),
    (
        "# **http://localhost:3000**，刷新",
        "**[http://localhost:3000](http://localhost:3000)**，刷新",
    ),
    (
        "| a |\n| - |\n| **http://localhost:3000**，刷新 |",
        "a**[http://localhost:3000](http://localhost:3000)**，刷新",
    ),
    (
        "www.example.com/preview。下一句",
        "[www.example.com/preview](http://www.example.com/preview)。下一句",
    ),
    (
        "https://example.com/a_。下一句",
        "[https://example.com/a_](https://example.com/a_)。下一句",
    ),
    (
        "https://example.com/a.，下一句",
        "[https://example.com/a](https://example.com/a).，下一句",
    ),
    (
        "https://example.com/search?q=hello，world",
        "[https://example.com/search?q=hello](https://example.com/search?q=hello)，world",
    ),
    (
        "https://example.com/日本語，続き",
        "[https://example.com/日本語，続き](https://example.com/日本語，続き)",
    ),
    (
        "https://zh.wikipedia.org/wiki/北京（城市）",
        "[https://zh.wikipedia.org/wiki/北京（城市）](https://zh.wikipedia.org/wiki/北京（城市）)",
    ),
    (
        "https://example.com/a%EF%BC%8Cb",
        "[https://example.com/a%EF%BC%8Cb](https://example.com/a%EF%BC%8Cb)",
    ),
    (
        "<https://example.com/日本語，続き>",
        "[https://example.com/日本語，続き](https://example.com/日本語，続き)",
    ),
    (
        "[記事](https://example.com/a，b)",
        "[記事](https://example.com/a，b)",
    ),
    (
        "[http://example.com/a，b](http://example.com/a，b)",
        "[http://example.com/a，b](http://example.com/a，b)",
    ),
    ("`https://example.com/a。次`", "`https://example.com/a。次`"),
    (
        "منشور على https://example.com/report، ونسخته",
        "منشور على [https://example.com/report](https://example.com/report)، ونسخته",
    ),
    (
        "هل يعمل **http://localhost:3000**؟ نعم؛ www.example.com۔",
        "هل يعمل **[http://localhost:3000](http://localhost:3000)**؟ نعم؛ [www.example.com](http://www.example.com)۔",
    ),
    (
        "https://x.com/a_ https://x.com/b_",
        "[https://x.com/a_](https://x.com/a_) [https://x.com/b_](https://x.com/b_)",
    ),
];

fn preserves_bare_url_boundaries(plugins: &[RemarkPlugin]) {
    let processor = MarkdownProcessor::new(plugins.iter().copied());
    for url in [
        "https://x.com/dimasike_",
        "http://example.com/name__",
        "HTTPS://example.com/name_",
        "https://example.com/a_(b)_",
        "https://example.com/?name=value_",
        "https://example.com/#section_",
        "https://example.com/a_?name=value_#section_",
        "https://example.com/name~",
        "https://example.com/name~~",
        "https://example.com/name_~",
        "https://example.com/name~_",
        "https://example.com/name__~~_",
        "https://example.com/?name=value~",
        "https://example.com/#section~",
        "www.example.com/name_",
        "www.example.com/name~_",
        "WWW.example.com/name~~",
        "https://example.com/name-",
        "https://example.com/name/",
        "https://example.com/name%5F",
        "https://example.com/name%7E",
    ] {
        for punctuation in ["", ".", ",", "!", "?", ":", ";", ")", "]", "\""] {
            let markdown = format!("See {url}{punctuation} next");
            assert_eq!(
                shape(&parsed(&processor, &markdown)),
                format!("See [{url}]({}){punctuation} next", link_target(url)),
            );
        }
    }
    for (markdown, expected) in URL_BOUNDARIES {
        assert_eq!(
            shape(&parsed(&processor, markdown)),
            *expected,
            "{markdown}"
        );
    }
    for url in ["https://x.com/dimasike_", "www.example.com/name~_"] {
        let markdown = format!("{url}, next");
        let boundary = at(1, url.len() + 1, url.len());
        assert_matches(
            parsed(&processor, &markdown),
            &json!({ "children": [{ "children": [
                {
                    "type": "link",
                    "url": link_target(url),
                    "position": { "end": boundary },
                    "children": [
                        { "type": "text", "value": url, "position": { "end": boundary } },
                    ],
                },
                { "type": "text", "value": ", next", "position": { "start": boundary } },
            ] }] }),
        );
    }
}

// markdownPipeline.test.ts:17 (default)
#[test]
fn preserves_bare_url_boundaries_default() {
    preserves_bare_url_boundaries(&CHAT_MARKDOWN_REMARK_PLUGINS);
}

// markdownPipeline.test.ts:18 (with breaks)
#[test]
fn preserves_bare_url_boundaries_with_breaks() {
    preserves_bare_url_boundaries(&WITH_BREAKS);
}

fn descendants(node: &MarkdownAstNode) -> Vec<&MarkdownAstNode> {
    children(node)
        .iter()
        .flat_map(|child| std::iter::once(child).chain(descendants(child)))
        .collect()
}

/// The `value` or `url` of each node of a kind.
fn all_of<'a>(tree: &'a MarkdownAstNode, kind: &str) -> Vec<&'a str> {
    descendants(tree)
        .into_iter()
        .filter(|node| node.node_type == kind)
        .map(|node| {
            let text = if kind == "link" {
                &node.url
            } else {
                &node.value
            };
            text.as_deref().unwrap()
        })
        .collect()
}

// markdownPipeline.test.ts:182
#[test]
fn ends_bare_urls_at_cjk_and_arabic_punctuation_with_source_positions() {
    let processor = chat();
    let parse = |markdown: &str| parsed(&processor, markdown);
    let url = "http://localhost:18780";
    assert_matches(
        parse(&format!("第一行\n可以看了：**{url}**（已重启）。")),
        &json!({ "children": [{ "children": [
            {
                "type": "text",
                "value": "第一行\n可以看了：",
                "position": { "end": at(2, 6, 9) },
            },
            {
                "type": "strong",
                "position": { "start": at(2, 6, 9), "end": at(2, 32, 35) },
                "children": [{
                    "type": "link",
                    "url": url,
                    "position": { "start": at(2, 8, 11), "end": at(2, 30, 33) },
                    "children": [
                        { "type": "text", "value": url, "position": { "end": at(2, 30, 33) } },
                    ],
                }],
            },
            {
                "type": "text",
                "value": "（已重启）。",
                "position": { "start": at(2, 32, 35), "end": at(2, 38, 41) },
            },
        ] }] }),
    );
    // Markup the URL swallowed comes back once the URL ends.
    assert_matches(
        parse(&format!("打开 {url}，然后运行`pnpm dev`")),
        &json!({ "children": [{ "children": [
            { "type": "text", "value": "打开 " },
            { "type": "link", "url": url },
            { "type": "text", "value": "，然后运行" },
            { "type": "inlineCode", "value": "pnpm dev" },
        ] }] }),
    );
    // Every URL in one paragraph ends at its mark, with positions on its own line.
    let urls: Vec<String> = (0..300)
        .map(|index| format!("http://localhost:{index}"))
        .collect();
    let lines: Vec<String> = urls.iter().map(|url| format!("接口：{url}，")).collect();
    let tree = parse(&lines.join("\n"));
    let links: Vec<&MarkdownAstNode> = children(&children(&tree)[0])
        .iter()
        .filter(|node| node.node_type == "link")
        .collect();
    let found: Vec<&str> = links
        .iter()
        .filter_map(|link| link.url.as_deref())
        .collect();
    assert_eq!(found, urls);
    let last_line = lines[..299].join("\n").encode_utf16().count() + 1;
    assert_matches(
        links.last().unwrap(),
        &json!({ "position": {
            "start": at(300, 4, last_line + 3),
            "end": at(300, 24, last_line + 23),
        } }),
    );
    // Only a table unescapes `\|` in code, so that cell keeps its parse and the URL is cut.
    let cell = parse("| a |\n| - |\n| http://example.com， `a\\|b` |");
    assert_eq!(all_of(&cell, "link"), ["http://example.com"]);
    assert_eq!(all_of(&cell, "inlineCode"), ["a|b"]);
    // A task item's checkbox is not part of its paragraph's text.
    let task = parse("- [x] http://example.com，刷新");
    assert_eq!(all_of(&task, "text"), ["http://example.com", "，刷新"]);
    // A list item's indentation stays out of a code span that crosses lines.
    let code = parse("- `echo\n  hello` http://example.com，结束");
    assert_eq!(all_of(&code, "link"), ["http://example.com"]);
    assert_eq!(all_of(&code, "inlineCode"), ["echo\nhello"]);
    // A list item's continuation line parses the same on its own.
    assert_matches(
        parse(&format!("- 第一行\n  **{url}**（已重启）")),
        &json!({ "children": [{ "children": [{ "children": [{ "children": [
            { "type": "text", "value": "第一行\n" },
            { "type": "strong", "children": [{ "type": "link", "url": url }] },
            { "type": "text", "value": "（已重启）" },
        ] }] }] }] }),
    );
    // A quote's continuation line does not, so the URL ends and the asterisks stay as text.
    assert_matches(
        parse(&format!("> 第一行\n> **{url}**（已重启）")),
        &json!({ "children": [{ "children": [{ "children": [
            { "type": "text", "value": "第一行\n**" },
            { "type": "link", "url": url, "position": { "end": at(2, 27, 32) } },
            {
                "type": "text",
                "value": "**（已重启）",
                "position": { "start": at(2, 27, 32) },
            },
        ] }] }] }),
    );
}

fn insight_rule() -> String {
    "─".repeat(20)
}

fn insight_fence(body: &str, wrap: &str) -> String {
    let rule = insight_rule();
    format!("{wrap}★ Insight {rule}{wrap}\n{body}\n{wrap}{rule}{wrap}")
}

fn groups_insight_fences(wrap: &str) {
    let markdown = [
        "Before **bold** and [reference][src].",
        "",
        &insight_fence("- Also [reference][src].", wrap),
        "",
        "After.",
        "",
        "[src]:\n  https://example.com\n  \"Source\"",
    ]
    .join("\n");
    let plugins = CHAT_MARKDOWN_REMARK_PLUGINS.into_iter();
    let processor = MarkdownProcessor::new(plugins.chain([RemarkPlugin::AssistantInsights]));
    let tree = value(processor.render(&markdown, &markdown));
    let blocks: Vec<&Value> = items(&tree, "children")
        .filter(|node| node["type"] == "element")
        .collect();
    let names: Vec<&Value> = blocks.iter().map(|node| &node["tagName"]).collect();
    assert_eq!(names, ["p", "blockquote", "p"]);
    assert_eq!(blocks[1]["properties"]["dataAlert"], "insight");
    let written = tree.to_string();
    assert_eq!(
        written.matches(r#""href":"https://example.com""#).count(),
        2
    );
    assert!(written.contains(r#""tagName":"strong""#));
    assert!(!written.contains(&insight_rule()));
}

// markdownPipeline.test.ts:306 ("")
#[test]
fn groups_plain_insight_fences_while_preserving_surrounding_markdown() {
    groups_insight_fences("");
}

// markdownPipeline.test.ts:306 ("`")
#[test]
fn groups_code_insight_fences_while_preserving_surrounding_markdown() {
    groups_insight_fences("`");
}

// markdownPipeline.test.ts:344 (6 cases)
#[test]
fn leaves_literal_and_nested_insight_examples_unchanged() {
    let rule = insight_rule();
    let quoted = insight_fence("quoted", "")
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    for markdown in [
        format!("```text\n★ Insight {rule}\nliteral\n{rule}\n```"),
        format!("- ```text\n  ★ Insight {rule}\n  literal\n  {rule}\n  ```"),
        format!("    ★ Insight {rule}\n    literal\n    {rule}"),
        format!("Paragraph.\n    ★ Insight {rule}\n    literal\n    {rule}"),
        format!("`example\n★ Insight {rule}\nliteral\n{rule}\n`"),
        quoted,
    ] {
        let processor = insights();
        assert_eq!(
            parsed(&processor, &markdown),
            processor.parse(&markdown),
            "{markdown}"
        );
    }
}

fn types(node: &MarkdownAstNode) -> Vec<&str> {
    children(node)
        .iter()
        .map(|child| child.node_type.as_str())
        .collect()
}

// markdownPipeline.test.ts:350
#[test]
fn groups_streaming_bodies_and_several_insights_without_losing_code_or_headings() {
    let rule = insight_rule();
    let fence = insight_fence(&format!("```text\n{rule}\n```"), "");
    let markdown =
        format!("## Setup\n\n{fence}\n\n## Setup\n\n★ Insight {rule}\nStill **streaming**");
    let tree = parsed(&insights(), &markdown);
    assert_eq!(
        types(&tree),
        ["heading", "blockquote", "heading", "blockquote"]
    );
    assert_matches(
        &children(&tree)[1],
        &json!({ "children": [{ "type": "code", "value": rule }] }),
    );
    assert_matches(
        &children(&tree)[3],
        &json!({ "children": [{
            "type": "paragraph",
            "children": [{ "type": "text", "value": "Still " }, { "type": "strong" }],
        }] }),
    );
}

fn blockquote(tree: &MarkdownAstNode) -> &MarkdownAstNode {
    let mut blocks = children(tree).iter();
    blocks.find(|node| node.node_type == "blockquote").unwrap()
}

// markdownPipeline.test.ts:378
#[test]
fn keeps_reference_definitions_out_of_unfinished_streaming_code() {
    let rule = insight_rule();
    let markdown =
        format!("[src]: https://example.com\n\n★ Insight {rule}\n```ts\nconst value = 1");
    assert_matches(
        blockquote(&parsed(&insights(), &markdown)),
        &json!({ "children": [{ "type": "code", "value": "const value = 1" }] }),
    );
}

// markdownPipeline.test.ts:388
#[test]
fn preserves_footnotes_and_original_code_positions_across_a_callout() {
    let code = "```sh\necho hello\n```";
    let fence = insight_fence(code, "");
    let markdown = format!("Before[^n].\n\n{fence}\n\n[^n]: Footnote.");
    let plugins = [RemarkPlugin::AssistantInsights].into_iter();
    let tree = parsed(
        &MarkdownProcessor::new(plugins.chain(CHAT_MARKDOWN_REMARK_PLUGINS)),
        &markdown,
    );
    assert_matches(
        &children(&tree)[0],
        &json!({ "children": [
            { "type": "text", "value": "Before" },
            { "type": "footnoteReference", "identifier": "n" },
            { "type": "text", "value": "." },
        ] }),
    );
    assert_matches(
        children(&tree).last().unwrap(),
        &json!({ "type": "footnoteDefinition", "identifier": "n" }),
    );
    let position = children(blockquote(&tree))[0].position.clone().unwrap();
    let units: Vec<u16> = markdown.encode_utf16().collect();
    let written = &units[position.start.offset.unwrap()..position.end.offset.unwrap()];
    assert_eq!(String::from_utf16(written).unwrap(), code);
}

/// A tree as text, with property names as the tree has them.
fn write(node: &Value, out: &mut String) {
    out.push_str(node["value"].as_str().unwrap_or_default());
    let name = node["tagName"].as_str();
    if let Some(name) = name {
        out.push_str(&format!("<{name}"));
        for (property, value) in node["properties"].as_object().into_iter().flatten() {
            let text = match value {
                Value::Array(tokens) => tokens
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                value => value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned),
            };
            out.push_str(&format!(" {property}=\"{text}\""));
        }
        out.push('>');
    }
    for child in items(node, "children") {
        write(child, out);
    }
    if let Some(name) = name {
        out.push_str(&format!("</{name}>"));
    }
}

/// The tree after `remark-rehype` as text.
pub(crate) fn html(plugins: &[RemarkPlugin], markdown: &str) -> String {
    let processor = MarkdownProcessor::new(plugins.iter().copied());
    let mut out = String::new();
    write(&hast(&processor, markdown), &mut out);
    out
}

/// The tree after the raw HTML and the sanitizer as text.
fn rendered_html(markdown: &str) -> String {
    let mut out = String::new();
    write(&value(chat().render(markdown, markdown)), &mut out);
    out
}

/// `processor.runSync(processor.parse(markdown))` of the whole pipeline.
fn rendered(markdown: &str) -> Value {
    value(chat().render(markdown, ""))
}

// markdownPipeline.test.ts:410
#[test]
fn preserves_in_app_thread_links_through_the_shared_markdown_sanitizer() {
    let tree = rendered(
        "[Open thread](t3-thread://v1/thread)\n\n<t3-thread://v2/environment/thread:a%3A1>\n\n<a href=\"javascript:alert(1)\">Unsafe</a>",
    );
    assert_matches(
        &tree["children"][0],
        &json!({ "tagName": "p", "children": [{
            "tagName": "a",
            "properties": { "href": "t3-thread://v1/thread" },
            "children": [{ "type": "text", "value": "Open thread" }],
        }] }),
    );
    assert_matches(
        &tree["children"][2],
        &json!({ "tagName": "p", "children": [{
            "tagName": "a",
            "properties": { "href": "t3-thread://v2/environment/thread:a%3A1" },
            "children": [{ "type": "text", "value": "t3-thread://v2/environment/thread:a%3A1" }],
        }] }),
    );
    assert!(!tree.to_string().contains("javascript:"));
}

/// What the round trip through the HTML parser changes that renders the same.
fn comparable(node: &Value) -> Value {
    let mut result = node.clone();
    let fields = result.as_object_mut().unwrap();
    let children = fields.remove("children");
    if node["type"] == "text" || node["type"] == "root" {
        fields.remove("position");
        fields.remove("data");
    }
    let Some(Value::Array(children)) = children else {
        return result;
    };
    let mut merged: Vec<Value> = Vec::new();
    for child in children.iter().map(comparable) {
        match merged.last_mut() {
            Some(last) if last["type"] == "text" && child["type"] == "text" => {
                let text = [last["value"].as_str(), child["value"].as_str()];
                last["value"] = text.into_iter().flatten().collect::<String>().into();
            }
            _ => merged.push(child),
        }
    }
    // Blank text inside a table moves in front of it; the JSX runtime drops it in tables.
    let table = ["table", "thead", "tbody", "tfoot", "tr"];
    let in_table = table.iter().any(|name| node["tagName"] == *name);
    let kept = merged.iter().enumerate().filter(|(index, child)| {
        let is_blank = child["value"]
            .as_str()
            .is_none_or(|value| js_trim(value).is_empty());
        let before_table = merged
            .get(index + 1)
            .is_some_and(|next| next["tagName"] == "table");
        child["type"] != "text" || !is_blank || !(in_table || before_table)
    });
    result["children"] = kept.map(|(_, child)| child.clone()).collect();
    result
}

// markdownPipeline.test.ts:444
#[test]
fn builds_the_tree_rehype_raw_builds_for_markdown_without_html() {
    for markdown in [
        "- [ ] open\n- [x] done\n\nNote[^1]\n\n[^1]: The note.",
        "| a | b |\n| :- | -: |\n| `c` | ![d](./d.png) |\n\n```ts title=x\nconst a = 1;\n```",
        // The HTML parser moves the footnote's link out of the label's link.
        "[note[^x]](https://example.com)\n\n[^x]: text",
        "**a** **b**\r\n> - | a |\r\n>   | - |\r\n>   | b |\r\n\n-\tx\n\n  y",
    ] {
        let processor = chat();
        let mut tree = processor.parse(markdown);
        processor.run(&mut tree, "");
        let mut tree = remark_rehype(&tree);
        rehype_preserve_bare_anchor_placeholders(&mut tree);
        rehype_raw(&mut tree, "");
        rehype_preserve_image_source_meta(&mut tree);
        rehype_normalize_local_editor_links(&mut tree);
        let with_raw = value(sanitize_chat_hast(&tree));
        assert_eq!(
            comparable(&rendered(markdown)),
            comparable(&with_raw),
            "{markdown}"
        );
    }
}

/// The address of each link in the first block.
fn hrefs(tree: &Value) -> Vec<Option<&str>> {
    items(&tree["children"][0], "children")
        .filter(|node| node["tagName"] == "a")
        .map(|node| node["properties"]["href"].as_str())
        .collect()
}

// markdownPipeline.test.ts:496
#[test]
fn keeps_local_editor_file_links_but_not_other_schemes() {
    let tree = rendered(
        "[cursor](cursor://file/Users/me/repo/file.md:3) [code](vscode://file/Users/me/repo/file.md:3:7) [insiders](vscode-insiders://file/Users/me/repo/file.md) [unknown](foo://file/Users/me/repo/file.md) [zed](zed://file/Users/me/repo/file.md)",
    );
    assert_eq!(
        hrefs(&tree),
        [
            Some("cursor://file/Users/me/repo/file.md:3"),
            Some("vscode://file/Users/me/repo/file.md:3:7"),
            Some("vscode-insiders://file/Users/me/repo/file.md"),
            None,
            None,
        ]
    );
}

// markdownPipeline.test.ts:526
#[test]
fn keeps_mixed_case_local_editor_file_links_by_lowercasing_the_scheme() {
    let tree = rendered(
        "[upper](VSCODE://file/Users/me/repo/file.md:3:7) [mixed](Cursor://file/Users/me/repo/file.md:3) [other](FOO://file/Users/me/repo/file.md)",
    );
    assert_eq!(
        hrefs(&tree),
        [
            Some("vscode://file/Users/me/repo/file.md:3:7"),
            Some("cursor://file/Users/me/repo/file.md:3"),
            None,
        ]
    );
}

// markdownPipeline.test.ts:552
#[test]
fn keeps_backslashes_that_commonmark_would_read_as_escapes_in_prose_windows_paths() {
    fn text(node: &Value) -> String {
        if node["type"] == "text" {
            return node["value"].as_str().unwrap_or_default().to_owned();
        }
        let inner: String = items(node, "children").map(text).collect();
        if node["tagName"] == "code" {
            format!("<code>{inner}</code>")
        } else {
            inner
        }
    }
    for (markdown, expected) in [
        (
            r"Saved to C:\Users\me\.t3\_build and (C:\.scratch) and C:/work\.config.",
            r"Saved to C:\Users\me\.t3\_build and (C:\.scratch) and C:/work\.config.",
        ),
        (r"Escaped C:\\Users\\me", r"Escaped C:\\Users\\me"),
        (
            r"See C:\x and \*this\* and Note:\*that\*.",
            r"See C:\x and *this* and Note:*that*.",
        ),
        (
            r"`C:\me\.t3` and C:\me\.t3",
            r"<code>C:\me\.t3</code> and C:\me\.t3",
        ),
    ] {
        assert_eq!(text(&rendered(markdown)), expected);
    }
}

// markdownPipeline.test.ts:579
#[test]
fn keeps_an_image_on_its_own_line_under_a_label_but_leaves_inline_images_inline() {
    fn shape(node: &Value) -> String {
        match (node["type"].as_str(), node["tagName"].as_str()) {
            (Some("text"), _) => node["value"].as_str().unwrap_or_default().to_owned(),
            (_, Some(name @ ("br" | "img"))) => format!("<{name}>"),
            _ => items(node, "children").map(shape).collect(),
        }
    }
    for (markdown, expected) in [
        (
            "**Palette**\n![Palette](/tmp/palette.png)\n**Hero** (dark)\n![Hero](/tmp/hero.png)",
            "Palette<br>\n<img><br>\nHero (dark)<br>\n<img>",
        ),
        (
            "Built [![CI](/ci.svg)](/ci)\nand wrapped",
            "Built <img>\nand wrapped",
        ),
        ("Hard-wrapped\nprose", "Hard-wrapped\nprose"),
    ] {
        assert_eq!(shape(&rendered(markdown)), expected);
    }
}

/// The tree after `remark-rehype`.
fn hast(processor: &MarkdownProcessor, markdown: &str) -> Value {
    value(remark_rehype(&parsed(processor, markdown)))
}

// markdownPipeline.test.ts:601
#[test]
fn keeps_the_number_written_on_each_ordered_list_item_only_when_enabled() {
    fn values(node: &Value) -> Vec<Option<String>> {
        let own = (node["tagName"] == "li")
            .then(|| node["properties"]["value"].as_str().map(str::to_owned));
        own.into_iter()
            .chain(items(node, "children").flat_map(values))
            .collect()
    }
    let enabled = WITH_BREAKS
        .into_iter()
        .chain([RemarkPlugin::EnableOrderedListNumbers]);
    let processor = MarkdownProcessor::new(enabled);
    let render = |markdown: &str| values(&hast(&processor, markdown));
    let number = |value: &str| Some(value.to_owned());
    assert_eq!(
        render("3. first\n5. second\n6. third"),
        [None, number("5"), None]
    );
    assert_eq!(render("1. one\n1. one again"), [None, number("1")]);
    assert_eq!(render("> 1. quoted\n> 4. skipped"), [None, number("4")]);
    assert_eq!(
        render("1. outer\n   1. nested\n   7. jump\n9. back"),
        [None, None, number("7"), number("9")]
    );
    assert_eq!(render("1. one\n2. two\n- bullet"), [None, None, None]);
    assert_eq!(
        render("-       first block\n\n        3. first\n        5. second"),
        [None, None, number("5")]
    );
    let markdown =
        "3. first\n5. second\n\n-       first block\n\n        3. first\n        5. second";
    assert_eq!(
        values(&hast(&chat(), markdown)),
        [None, None, None, None, None]
    );
}

const SHOWN_BLOCKS: &str = "p li blockquote ul ol pre h1 h2 table tr";

/// The text a browser shows, by line: whitespace collapses except in `pre` and kept whitespace.
fn shown_text(tree: &Value) -> String {
    fn visit(node: &Value, keep: bool, out: &mut String) {
        let name = node["tagName"].as_str().unwrap_or_default();
        if node["type"] == "text" {
            let text = node["value"].as_str().unwrap_or_default();
            // Only spaces, tabs and line endings collapse; a no-break space shows.
            out.push_str(&if keep {
                text.replace(' ', "\u{1}").replace('\t', "\u{2}")
            } else {
                text.replace(['\t', '\r', '\n'], " ")
            });
        }
        // An image shows as something, which its alt text stands in for.
        out.push_str(node["properties"]["alt"].as_str().unwrap_or_default());
        let is_block = SHOWN_BLOCKS.split(' ').any(|block| block == name);
        if name == "br" || is_block {
            out.push('\n');
        }
        let is_kept = node["properties"].get("dataLeadingWhitespace").is_some();
        for child in items(node, "children") {
            visit(child, keep || name == "pre" || is_kept, out);
        }
        if is_block {
            out.push('\n');
        }
    }
    let mut out = String::new();
    visit(tree, false, &mut out);
    let lines = out.split('\n').map(|line| {
        let words = line.split(' ').filter(|word| !word.is_empty());
        words.collect::<Vec<_>>().join(" ")
    });
    let lines: Vec<String> = lines.filter(|line| !line.is_empty()).collect();
    lines
        .join("\n")
        .replace('\u{1}', " ")
        .replace('\u{2}', "\t")
}

struct UserMessages {
    user: MarkdownProcessor,
    /// The user pipeline as it was before leading whitespace was kept.
    common_mark: MarkdownProcessor,
}

impl UserMessages {
    fn new() -> Self {
        let plugins = WITH_BREAKS.into_iter();
        Self {
            user: MarkdownProcessor::new(plugins.clone().chain(USER_PLUGINS)),
            common_mark: MarkdownProcessor::new(plugins.chain([RemarkPlugin::Gfm {
                single_tilde: Some(false),
            }])),
        }
    }

    fn user(&self, markdown: &str) -> Value {
        hast(&self.user, markdown)
    }

    fn common_mark(&self, markdown: &str) -> Value {
        hast(&self.common_mark, markdown)
    }

    fn shown(&self, markdown: &str) -> String {
        shown_text(&self.user(markdown))
    }
}

/// The tree with the restored indentation taken out, with the empty texts and positions it leaves.
fn without_restored_whitespace(node: &Value) -> Value {
    let mut node = node.clone();
    let fields = node.as_object_mut().unwrap();
    fields.remove("position");
    if let Some(Value::Array(children)) = fields.get_mut("children") {
        children.retain(|child| {
            let is_empty = child["type"] == "text" && child["value"] == "";
            !is_empty && child["properties"].get("dataLeadingWhitespace").is_none()
        });
        for child in children {
            *child = without_restored_whitespace(child);
        }
    }
    node
}

/// Each link's text and where it goes.
fn link_targets(node: &Value) -> Vec<(String, Value)> {
    match node["properties"].get("href") {
        Some(href) => vec![(shown_text(node), href.clone())],
        None => items(node, "children").flat_map(link_targets).collect(),
    }
}

// markdownPipeline.test.ts:729
#[test]
fn shows_the_spaces_and_tabs_typed_at_the_start_of_each_line_of_a_user_message() {
    let messages = UserMessages::new();
    let outline = "Plan\n   Step one\n   Step two\n        Detail a\n        Detail b";
    assert_eq!(messages.shown(outline), outline);
    assert_eq!(messages.shown(&outline.replace('\n', "\r\n")), outline);
    for (markdown, expected) in [
        (
            "   First line\nnext\n\n  New paragraph",
            "   First line\nnext\n  New paragraph",
        ),
        ("Plan\n\tTabbed\n \t Mixed", "Plan\n\tTabbed\n \t Mixed"),
        (
            "Plan  \n   After a hard break\\\n   and an escaped one",
            "Plan\n   After a hard break\n   and an escaped one",
        ),
        // In a container, only whitespace past its own structure counts.
        ("- item\n  continued", "item\ncontinued"),
        ("- item\n    more", "item\n  more"),
        ("- item\ncontinued", "item\ncontinued"),
        ("- item\n continued", "item\ncontinued"),
        ("1. one\n      two", "one\n   two"),
        ("- item\n\tsplit tab", "item\n  split tab"),
        (
            "- item\n\n     second paragraph",
            "item\n   second paragraph",
        ),
        // An item's content starts after its marker and the marker's spacing. A task's checkbox is
        // content, so it does not move where continuation lines start, however the task begins.
        (
            "- [ ] task\n      under the task",
            "task\n    under the task",
        ),
        ("- [ ] task\n    detail", "task\n  detail"),
        ("- [ ] **task**\n    detail", "task\n  detail"),
        (
            "- [ ] [task](https://example.com)\n    detail",
            "task\n  detail",
        ),
        ("- [ ] `task`\n    detail", "task\n  detail"),
        ("-   x\n     y", "x\n y"),
        ("-    x\n         y", "x\n    y"),
        ("-\tx\n\t  y", "x\n  y"),
        ("10.  x\n       y", "x\n  y"),
        ("> a\n>    b", "a\n   b"),
        (">    first", "   first"),
        ("> a\n   lazy", "a\nlazy"),
        ("> - item\n>     more", "item\n  more"),
        ("- > a\n  >    b", "a\n   b"),
        ("- a\n  - b\n      c", "a\nb\n  c"),
        // List recovery reparses over-indented content; its first line sets the indentation.
        (
            "-       first block\n        continued\n          deeper",
            "first block\ncontinued\n  deeper",
        ),
        // Converting to HTML also drops the spaces that start code or a link's text after a line
        // break.
        ("a\n   ` npm i`", "a\n   npm i"),
        ("a\n  [ docs](https://example.com)", "a\n  docs"),
        // A line whose text starts with whitespace the browser hides keeps no indentation, as
        // without it.
        ("  &#32;b", "b"),
        ("a\n   ***&#32;b***", "a\nb"),
    ] {
        assert_eq!(messages.shown(markdown), expected, "{markdown:?}");
    }

    // A space or tab written as a character reference after the indentation is dropped, as it is
    // without the indentation; only the typed indentation is added.
    for reference in ["&#32;", "&#x20;", "&#9;", "&Tab;"] {
        assert_eq!(messages.shown(&format!("a\n {reference}b")), "a\n b");
        assert_eq!(messages.shown(&format!("a  \n\t{reference}b")), "a\n\tb");
        assert_eq!(
            messages.shown(&format!("a\\\r\n  {reference}{reference}b")),
            "a\n  b"
        );
    }

    // Only the indentation is added: formatting, code, links and alerts render as without it.
    let inline = "Plan\n   **bold** [link](https://example.com) `code` ~/a and ~~gone~~ /tmp/a.ts";
    let alert = ">  [!NOTE]\n>    indented body";
    assert_eq!(
        messages.shown(inline),
        "Plan\n   bold link code ~/a and gone /tmp/a.ts"
    );
    assert_eq!(messages.shown(alert), "   indented body");
    for markdown in [inline, alert] {
        assert_eq!(
            without_restored_whitespace(&messages.user(markdown)),
            without_restored_whitespace(&messages.common_mark(markdown)),
        );
    }
    let targets = link_targets(&messages.user(inline));
    assert_eq!(targets, link_targets(&messages.common_mark(inline)));
    let labels: Vec<&str> = targets.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(labels, ["link", "/tmp/a.ts"]);

    // A line ending written as a character reference is not a source line: it never takes a typed
    // line's indentation, and no typed line's indentation moves onto it.
    let decoded = messages.shown("a &#10; b\n  c");
    let decoded: Vec<&str> = decoded.split('\n').collect();
    assert_eq!(decoded[..2], ["a", "b"]);
    assert!(["c", "  c"].contains(&decoded[2]));

    // Code, and agent replies, keep CommonMark's reading.
    for markdown in [
        "```\n   code\n  more\n```",
        "Plan\n\n    code\n      deeper",
        "- item\n\n      code",
    ] {
        assert_eq!(messages.user(markdown), messages.common_mark(markdown));
    }
    for processor in [chat(), MarkdownProcessor::new(WITH_BREAKS)] {
        assert_eq!(
            shown_text(&hast(&processor, outline)).replace('\n', " "),
            "Plan Step one Step two Detail a Detail b"
        );
    }
}

// markdownPipeline.test.ts:818
#[test]
fn adds_only_the_typed_indentation_and_renders_what_follows_it_as_without_it() {
    let messages = UserMessages::new();
    let check = |indent: &str, markdown: &str| {
        let (user, common_mark) = (messages.user(markdown), messages.common_mark(markdown));
        assert_eq!(
            without_restored_whitespace(&user),
            without_restored_whitespace(&common_mark),
            "{markdown:?}"
        );
        let (shown, before) = (shown_text(&user), shown_text(&common_mark));
        assert_eq!(
            shown.split('\n').count(),
            before.split('\n').count(),
            "{markdown:?}"
        );
        for (line, before) in shown.split('\n').zip(before.split('\n')) {
            assert!(
                line == before || line == format!("{indent}{before}"),
                "{markdown:?}: {line:?} for {before:?}"
            );
        }
    };
    let starts = [
        "b",
        "*b*",
        "`b`",
        "~~b~~",
        "[b](https://example.com)",
        "![b](https://example.com/b.png)",
        "https://example.com/b",
        "/tmp/b.ts",
        "~/b",
        "@b",
        "$b",
        "&amp;b",
        "&nbsp;b",
        // Spaces and tabs written as character references, which a line start drops.
        "&#32;b",
        "&#x20;b",
        "&#9;b",
        "&Tab;b",
        "&#32;&#9;b",
        "&#32;* b",
        "&#32;`b`",
        "&#32;**b**",
        // Content whose first character is a space.
        "` b`",
        "[ b](https://example.com)",
        "**&#32;b**",
        "***&#32;b***",
        "[ b]",
    ];
    for indent in ["", " ", "   ", "\t", " \t"] {
        for start in starts {
            // Without the indentation, an image alone on a CRLF line breaks twice: the image-line
            // break leaves the CR behind, which breaks again.
            let joins: &[&str] = if start.starts_with('!') {
                &["\n", "  \n", "\\\n"]
            } else {
                &["\n", "\r\n", "  \n", "\\\n"]
            };
            for join in joins {
                check(indent, &format!("a{join}{indent}{start}"));
                check(indent, &format!("> a{join}> {indent}{start}"));
                check(indent, &format!("- a{join}  {indent}{start}"));
            }
            // A paragraph's first line takes at most three spaces before it reads as code.
            if !indent.contains('\t') {
                check(indent, &format!("{indent}{start}"));
                check(indent, &format!("> {indent}{start}"));
            }
        }
    }
}

// markdownPipeline.test.ts:880
#[test]
fn moves_a_pictures_color_scheme_sources_onto_its_img() {
    fn elements(node: &Value) -> Vec<&Value> {
        let own = node.get("tagName").is_some().then_some(node);
        own.into_iter()
            .chain(items(node, "children").flat_map(elements))
            .collect()
    }
    let tree = rendered(
        &[
            "<picture>",
            r#"  <source media="(prefers-color-scheme: dark)" srcset="docs/dark.webp 1x, docs/dark@2x.webp 2x">"#,
            r#"  <source media="(prefers-color-scheme: dark)" srcset="docs/dark-unused.webp">"#,
            r#"  <source media="(min-width: 600px)" srcset="docs/wide.webp">"#,
            r#"  <img src="docs/light.webp" alt="Studio">"#,
            "</picture>",
            "",
            r#"<picture><source media="(prefers-color-scheme: light)" srcset="javascript:alert(1)"><img src="docs/dark.webp"></picture>"#,
            "",
            r#"<picture><source media="(prefers-color-scheme: dark)" srcset="C:\shots\dark.png"><img src="C:\shots\light.png"></picture>"#,
        ]
        .join("\n"),
    );
    let elements = elements(&tree);
    let names: Vec<&Value> = elements.iter().map(|node| &node["tagName"]).collect();
    assert_eq!(
        names,
        [
            "picture", "img", "p", "picture", "img", "p", "picture", "img"
        ]
    );
    let images = elements.iter().filter(|node| node["tagName"] == "img");
    let images: Vec<&Value> = images.map(|node| &node["properties"]).collect();
    assert_eq!(
        images,
        [
            &json!({ "src": "docs/light.webp", "alt": "Studio", "dataDarkSrc": "docs/dark.webp" }),
            &json!({ "src": "docs/dark.webp" }),
            &json!({
                "dataLocalSrc": r"C:\shots\light.png",
                "dataDarkSrc": "file:///C:/shots/dark.png",
            }),
        ]
    );
}

// markdownPipeline.test.ts:918
#[test]
fn links_complete_absolute_paths_in_prose_and_skips_shortened_ones() {
    let path =
        "/tmp/claude-1000/-home-user--t3-worktrees-app-t3-abc123/session/scratchpad/notes.md";
    let web = format!("https://example.com{path}");
    let line = format!("{path}:12");
    let cases: [(String, &[&str]); 10] = [
        (
            format!("Saved to {path} and /tmp/other.txt."),
            &[path, "/tmp/other.txt"],
        ),
        (format!("See ({path}:12)."), &[&line]),
        (
            "See /tmp/report(1).txt. and /tmp/app/[id]/page.tsx.".to_owned(),
            &["/tmp/report(1).txt", "/tmp/app/[id]/page.tsx"],
        ),
        (
            "(see /tmp/claude-1000/...). and /tmp/claude-1000/….".to_owned(),
            &[],
        ),
        (
            "Served at /index.html; GET /api/users.json; see /tmp/x.md:3.".to_owned(),
            &["/tmp/x.md:3"],
        ),
        (
            r#"<a title="</a>" href="https://example.com">/tmp/notes.md</a> and **<a href="x">/tmp/a.md</a>**"#
                .to_owned(),
            &[],
        ),
        (
            "Config lives in /Users/me/Library/Application Support/Ortres/settings.json now."
                .to_owned(),
            &[],
        ),
        (format!("/chat/settings and {web}"), &[&web]),
        (format!("[notes]({path}) and `{path}`"), &[path]),
        (format!("```\n{path}\n```"), &[]),
    ];
    for (markdown, expected) in cases {
        let tree = parsed(&chat(), &markdown);
        assert_eq!(all_of(&tree, "link"), expected, "{markdown}");
    }
}

/// What parse5 7.3.0 does, recorded from the JavaScript pipeline.
#[test]
fn reads_unfinished_html_as_parse5_does() {
    let cases = [
        ("<div>a &", "<div>a </div>"),
        ("<div>&lt;b&gt;", "<div><b></div>"),
        ("<div>&foo", "<div>&foo</div>"),
        ("a <!X> b", "<p>a  b</p>"),
        ("<!X>  | ", ""),
        ("a <title> </b> c</title> d", "<p>a   c d</p>"),
        ("<table>a&amp;b\n\nw", "a&b\n<p>w</p><table></table>"),
        ("<style><!-- a --></style>b", "<!-- a -->b"),
    ];
    for (markdown, expected) in cases {
        assert_eq!(rendered_html(markdown), expected, "{markdown}");
    }
    let tree = value(chat().render("<p>\n\n```", "<p>\n\n```"));
    let code = &tree["children"][1]["children"][0];
    assert_eq!(code["children"][0]["value"], "");
}

/// Tags that html5ever and parse5 7.3.0 treat differently. Each result but the last two is also
/// what the JavaScript pipeline gives.
#[test]
fn reads_malformed_tags_as_parse5_does() {
    let head = "<table><thead><tr><th>a</th><th></th></tr></thead><tbody><tr>";
    let cases = [
        // An end tag cut short in an element that holds only text.
        ("b<textarea></d><s>x", "<p>bx</p>".to_owned()),
        ("m<title></m></el>", "<p>m</</p>".to_owned()),
        ("<div>&<!", "<div>&</div>".to_owned()),
        (
            "y<style>&\n\nb<i>x</i>",
            "<p>y&\n</p><p>b<i>x</i></p>".to_owned(),
        ),
        // HTML in SVG and MathML.
        (
            "x <svg><foreignObject><br>y</foreignObject></svg>",
            "<p>x <br></br>y</p>".to_owned(),
        ),
        (
            "- <svg><foreignObject><li>x",
            "<ul>\n<li><li>x</li>\n</li></ul>".to_owned(),
        ),
        (
            "<math><annotation-xml encoding=\"text/html\">\n- a",
            "<p><p></p>\n<ul>\n<li>a</li>\n</ul></p>".to_owned(),
        ),
        // Table sections without a table.
        ("<thead></table>u", "u".to_owned()),
        ("<thead><col>.", ".".to_owned()),
        ("<tr></tbody>u", "u".to_owned()),
        // What a table cell leaves open does not swallow the rest.
        (
            "a||\n-|-\n|<template>\n\nafter",
            format!(
                "{}{head}<td>\n</td></tr></tbody></table>\n<p>after</p>",
                "\n".repeat(10)
            ),
        ),
        (
            "a||\n-|-\n|<select><b>x\n\nafter",
            format!(
                "{}{head}<td>x</td><td></td></tr></tbody></table>\n<p>after</p>",
                "\n".repeat(13)
            ),
        ),
        // Only text gets through in a `<select>`.
        (
            "<select><b>x</b><a href=\"https://x.com\">y</a><img src=\"s.png\"></select>z",
            "<p>xyz</p>".to_owned(),
        ),
        (
            "<select><option>x<textarea>y</textarea>",
            "<p>xy</p>".to_owned(),
        ),
        ("<select><script>a", "<p></p>".to_owned()),
        ("<select><style>a</style>b", "<p>ab</p>".to_owned()),
        // parse5 ends the span here, as the HTML standard does.
        (
            "<span><isindex></span>*",
            "<p><span>*</span></p>".to_owned(),
        ),
        // parse5 reads an end tag here. The HTML standard has text, as this has.
        (
            "><iframe>\n# </h1>",
            "<blockquote>\n\n\n<h1></h1></h1></blockquote>".to_owned(),
        ),
    ];
    for (markdown, expected) in cases {
        assert_eq!(rendered_html(markdown), expected, "{markdown}");
    }
    // The checkbox has no end tag, which would end the text of the `<textarea>`.
    let html = rendered_html("t<textarea>\n- [ ] <r>");
    assert!(html.contains("</input> <r></li>"), "{html}");
}

#[test]
fn places_tags_in_the_source() {
    let markdown = "a&lt;<b>c</b> <i>d";
    let tree = value(chat().render(markdown, markdown));
    let paragraph = &tree["children"][0]["children"];
    let offsets = |node: &Value| {
        let position = &node["position"];
        (
            position["start"]["offset"].clone(),
            position["end"]["offset"].clone(),
        )
    };
    assert_eq!(offsets(&paragraph[1]), (json!(5), json!(13)));
    assert_eq!(offsets(&paragraph[3]), (json!(14), json!(18)));

    let markdown = "<div>a&lt;<b>c</b><i>d";
    let tree = value(chat().render(markdown, markdown));
    let children = &tree["children"][0]["children"];
    assert_eq!(offsets(&children[1]), (json!(10), json!(18)));
    assert_eq!(offsets(&children[2]), (json!(18), json!(22)));

    // The JavaScript puts this end behind the unfinished comment, at 13.
    let markdown = "<div>x <!-- y";
    let tree = value(chat().render(markdown, markdown));
    let text = &tree["children"][0]["children"][0];
    assert_eq!(offsets(text), (json!(5), json!(7)));
}

#[test]
fn keeps_the_text_of_very_deep_html() {
    let markdown = format!("<div>{}deep", "<b>".repeat(20_000));
    let html = rendered_html(&markdown);
    assert!(html.contains("deep"));
    assert!(html.matches("<b>").count() < 256);
}

/// `rust/fixtures/markdown/hast.json`, which `packages/shared/scripts/rust-markdown-golden.ts`
/// records.
#[test]
fn builds_each_tree_the_javascript_pipeline_builds() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/markdown/hast.json"
    );
    let cases: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for case in cases.as_array().unwrap() {
        let markdown = case["markdown"].as_str().unwrap();
        let processor = if case["plugins"] == "user" {
            let plugins = WITH_BREAKS.into_iter().chain(USER_PLUGINS);
            MarkdownProcessor::new(plugins.chain([RemarkPlugin::EnableOrderedListNumbers]))
        } else {
            chat()
        };
        let mdast = parsed(&processor, markdown);
        assert_eq!(value(&mdast), case["mdast"], "{markdown}");
        assert_eq!(value(remark_rehype(&mdast)), case["hast"], "{markdown}");
        let rendered = value(processor.render(markdown, markdown));
        assert_eq!(rendered, case["rendered"], "{markdown}");
    }
}
