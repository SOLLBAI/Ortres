#![allow(dead_code)]

//! `THREAD_FIND_BLOCK_TAGS`, ported from `packages/shared/src/threadFindBlockTags.ts`.

/// `THREAD_FIND_BLOCK_TAGS`.
pub const THREAD_FIND_BLOCK_TAGS: [&str; 36] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "br",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "figcaption",
    "figure",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "th",
    "thead",
    "tr",
    "ul",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_the_block_tags_in_order() {
        assert_eq!(THREAD_FIND_BLOCK_TAGS.len(), 36);
        assert_eq!(THREAD_FIND_BLOCK_TAGS[0], "address");
        assert_eq!(THREAD_FIND_BLOCK_TAGS[19], "header");
        assert_eq!(THREAD_FIND_BLOCK_TAGS[35], "ul");
    }
}
