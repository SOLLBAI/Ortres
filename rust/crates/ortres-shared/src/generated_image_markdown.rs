//! Port of `packages/shared/src/generatedImageMarkdown.ts`.

use std::collections::HashSet;

use ortres_paths::{is_unc_path, is_windows_drive_path, normalize_project_path_for_comparison};

use crate::markdown_file_links::markdown_destination_host_path;
use crate::markdown_pipeline::chat_markdown_image_sources;
use crate::micromark::{ParseOptions, from_markdown};

const RAW_TEXT_TAGS: [&str; 4] = ["script", "pre", "style", "textarea"];

fn image_embed(path: &str) -> String {
    // Forward slashes read the same in every client parser; UNC paths also need file: to
    // distinguish them from protocol-relative web URLs.
    let destination = if is_windows_drive_path(path) {
        path.replace('\\', "/")
    } else if is_unc_path(path) {
        format!("file:{}", path.replace('\\', "/"))
    } else {
        path.to_owned()
    };
    // Clients split `?`/`#`, decode `%` and `&` entities, and read POSIX backslashes as escapes;
    // line breaks end an angle destination.
    let mut escaped = String::with_capacity(destination.len());
    for character in destination.chars() {
        match character {
            '%' => escaped.push_str("%25"),
            '?' => escaped.push_str("%3F"),
            '#' => escaped.push_str("%23"),
            '&' => escaped.push_str("%26"),
            '\\' => escaped.push_str("%5C"),
            '\r' => escaped.push_str("%0D"),
            '\n' => escaped.push_str("%0A"),
            '<' | '>' => escaped.extend(['\\', character]),
            _ => escaped.push(character),
        }
    }
    format!("![](<{escaped}>)")
}

/// `/^ {0,3}/`, then the rest.
fn without_indent(line: &str) -> &str {
    let indent = line
        .bytes()
        .take(3)
        .take_while(|byte| *byte == b' ')
        .count();
    &line[indent..]
}

/// `` /^ {0,3}(`{3,}|~{3,})/ ``: the fence and what follows it.
fn fence(line: &str) -> Option<(&str, &str)> {
    let line = without_indent(line);
    let mark = line
        .chars()
        .next()
        .filter(|mark| matches!(mark, '`' | '~'))?;
    let rest = line.trim_start_matches(mark);
    let fence = &line[..line.len() - rest.len()];
    (fence.len() >= 3).then_some((fence, rest))
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// An unclosed fence or raw HTML block swallows the rest of the reply. Only a root-level block
/// can swallow appended embeds; nested ones end with their container.
fn unclosed_block_end(text: &str) -> Option<String> {
    let tree = from_markdown(text, ParseOptions::default());
    let last = tree.children?.pop()?;
    let position = last.position?;
    let units: Vec<u16> = text.encode_utf16().collect();
    let source = String::from_utf16_lossy(units.get(position.start.offset?..position.end.offset?)?);
    match last.node_type.as_str() {
        "html" => {
            let start = without_indent(&source);
            let tag = start.strip_prefix('<').and_then(|name| {
                RAW_TEXT_TAGS
                    .into_iter()
                    .find(|tag| {
                        starts_with_ignore_case(name, tag)
                            && name[tag.len()..]
                                .chars()
                                .next()
                                .is_none_or(|after| after == '>' || after.is_whitespace())
                    })
                    .map(|tag| &name[..tag.len()])
            });
            if let Some(tag) = tag {
                let lower = source.to_ascii_lowercase();
                let closed = RAW_TEXT_TAGS
                    .iter()
                    .any(|tag| lower.contains(&format!("</{tag}>")));
                return (!closed).then(|| format!("</{tag}>"));
            }
            (start.starts_with("<!--") && !source.contains("-->")).then(|| "-->".to_owned())
        }
        "code" => {
            let (opening, _) = fence(&source)?;
            let source = source.replace("\r\n", "\n");
            let mut lines = source.split(['\r', '\n']);
            lines.next();
            let closed = lines
                .next_back()
                .and_then(fence)
                .is_some_and(|(closing, rest)| {
                    closing.as_bytes()[0] == opening.as_bytes()[0]
                        && closing.len() >= opening.len()
                        && rest
                            .chars()
                            .all(|character| matches!(character, ' ' | '\t'))
                });
            (!closed).then(|| opening.to_owned())
        }
        _ => None,
    }
}

/// `appendGeneratedImageEmbeds`: appends an embed for each saved image the reply does not already
/// show.
pub fn append_generated_image_embeds<'a>(
    text: &str,
    saved_paths: impl IntoIterator<Item = &'a str>,
) -> String {
    let mut shown: HashSet<String> = chat_markdown_image_sources(text)
        .iter()
        .filter_map(|source| markdown_destination_host_path(source))
        .map(|path| normalize_project_path_for_comparison(&path))
        .collect();
    let missing: Vec<&str> = saved_paths
        .into_iter()
        .filter(|path| shown.insert(normalize_project_path_for_comparison(path)))
        .collect();
    if missing.is_empty() {
        return text.to_owned();
    }
    let mut result = text.to_owned();
    if let Some(end) = unclosed_block_end(text) {
        if !text.ends_with(['\r', '\n']) {
            result.push('\n');
        }
        result.push_str(&end);
    }
    for path in missing {
        if !result.is_empty() {
            result.push_str("\n\n");
        }
        result.push_str(&image_embed(path));
    }
    result
}

/// `generatedImageMarkdown.test.ts`.
#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::append_generated_image_embeds;

    #[test]
    fn generated_image_embeds() {
        let cases: [(&str, &str, &[&str], &str); 7] = [
            (
                "appends each new image once",
                "Done.",
                &["/tmp/a.png", "/tmp/b.png", "/tmp/a.png"],
                "Done.\n\n![](</tmp/a.png>)\n\n![](</tmp/b.png>)",
            ),
            (
                "skips images the reply already shows",
                r"![A](</tmp/a b.png>) ![B](c:\Users\me\.codex\b.png) ![C][a\*b] ![D][unc]

[a\*b]: c:\Users\me\.codex\c.png
[unc]: <\\HOST\Share\d.png>

![E](file://host/share/e.png)",
                &[
                    "/tmp/a b.png",
                    r"C:\Users\Me\.codex\b.png",
                    r"C:\Users\Me\.codex\c.png",
                    r"\\host\share\d.png",
                    r"\\HOST\SHARE\e.png",
                    "/tmp/C.png",
                ],
                r"![A](</tmp/a b.png>) ![B](c:\Users\me\.codex\b.png) ![C][a\*b] ![D][unc]

[a\*b]: c:\Users\me\.codex\c.png
[unc]: <\\HOST\Share\d.png>

![E](file://host/share/e.png)

![](</tmp/C.png>)",
            ),
            (
                "links, code and escaped embeds still need a preview",
                "[open](/tmp/a.png) `![](/tmp/a.png)`\n\n```md\n![](/tmp/a.png)\n```\n\\![](/tmp/a.png)",
                &["/tmp/a.png"],
                "[open](/tmp/a.png) `![](/tmp/a.png)`\n\n```md\n![](/tmp/a.png)\n```\n\\![](/tmp/a.png)\n\n![](</tmp/a.png>)",
            ),
            (
                "an unclosed trailing fence is closed first",
                "Created.\n\n~~~js\nconsole.log(\"done\");",
                &["/tmp/a.png"],
                "Created.\n\n~~~js\nconsole.log(\"done\");\n~~~\n\n![](</tmp/a.png>)",
            ),
            (
                "an unclosed trailing HTML comment is closed first",
                "<!--\n![](</tmp/a.png>)",
                &["/tmp/a.png"],
                "<!--\n![](</tmp/a.png>)\n-->\n\n![](</tmp/a.png>)",
            ),
            (
                "an unclosed trailing raw HTML block is closed first",
                "<pre>\nlog",
                &["/tmp/a.png"],
                "<pre>\nlog\n</pre>\n\n![](</tmp/a.png>)",
            ),
            (
                "Windows, UNC and reserved characters keep their path",
                "",
                &[
                    r"C:\Users\me\a b#1.png",
                    r"\\host\share\a.png",
                    "/tmp/a#b?100%25&copy;\\!\n<x>.png",
                ],
                "![](<C:/Users/me/a b%231.png>)\n\n![](<file://host/share/a.png>)\n\n![](</tmp/a%23b%3F100%2525%26copy;%5C!%0A\\<x\\>.png>)",
            ),
        ];
        for (name, text, saved, expected) in cases {
            let result = append_generated_image_embeds(text, saved.iter().copied());
            assert_eq!(result, expected, "{name}");
            // Clients read every appended embed back as its saved file.
            assert_eq!(
                append_generated_image_embeds(&result, saved.iter().copied()),
                result,
                "{name}"
            );
        }
    }
}
