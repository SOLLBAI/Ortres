# X820 `packages/shared/src/markdownLeadingWhitespace.ts` — Rust port analysis

Snapshot: `origin/main` at `8d5019038` (2026-12-19). Issue: #2115. Target: `rust/crates/ortres-shared/src/markdown_leading_whitespace.rs`.

**Result: BLOCKED by missing mdast/unified AST/plugin foundations and incomplete dependency-provided AST.** Declared dependency #1961 is merged, but `markdownGithubAlerts.ts`'s Rust port only defines a minimal `MarkdownAstNode` (no `position`, no `hName`/full `hProperties`, `type`/`value` as `Option<...>`), while this 381-line module needs mdast `Root`/`MarkdownNode` positions, parent/child offsets, `data.hName`/`data.hProperties`, and unified `Transformer`/processor identity (`WeakSet<object>`). This branch is docs-only (`docs/2115-markdown-leading-whitespace-analysis`); no Rust code is drafted. Existing branch `feat/light-x-batch4-2122-2123-2115` only holds an older light breakdown doc (`0e4cdc0f5`), no Rust implementation; `docs/rust-ports/2111-2115-md-composer-analysis.md` has the earlier batch note.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1961 X820 predecessor `markdownGithubAlerts.ts` | Closed Done, PR #3225 merged | `ortres-shared/src/markdown_github_alerts.rs` exists (283 lines): `MarkdownAstNodeData { h_properties: Option<Map<String,Value>> }`, `MarkdownAstNode { r#type: Option<String>, value: Option<Value>, data: Option<MarkdownAstNodeData>, children: Option<Vec<MarkdownAstNode>> }`, `GITHUB_ALERT_MARKER = r"^\[!(NOTE\|TIP\|IMPORTANT\|WARNING\|CAUTION)\](?:\r?\n\|$)"`, alert transforms. Lacks `position: { start/end { line, column, offset } }`, node `value: String` for non-text nodes, `data.hName`, and stable `children` presence; cannot host this module's `MarkdownNode` as-is. |
| mdast `Root` / `MarkdownNode` positions | **Not ported** | File imports `type { Root } from "mdast"` and `type { Transformer } from "unified"` (L1-2); Rust has no mdast/unified crate or AST parser (`Cargo.lock` no markdown/unified crates). |

Per rule 1, #2115 stops here (dependency merged but required imports/types from mdast/unified are not ported and are not listed in `Depends on`).

## Declarations in scope (381 lines) checklist

- Types/interfaces:
  - `MarkdownPoint { line: number; column: number; offset: number }`; `MarkdownNode` with `type`, optional `value: string`, optional `data: { hName?: string; hProperties?: Record<string, unknown> }`, optional `children: MarkdownNode[]`, optional `position: { start: MarkdownPoint; end: MarkdownPoint }` (mdast node superset used).
  - `Container = { kind: "quote"; node: MarkdownNode } | { kind: "item"; node: MarkdownNode; indent: number }`.
  - `Cursor { offset: number; column: number; insideTab: boolean }`.
  - `Source { text: string; lineStarts: number[] }` (offset per line).
- Constants:
  - `LINE_ENDING = /\r\n|\r|\n/g`; `MAY_KEEP_WHITESPACE = /(?:^|[\r\n])[ \t]|>(?:\t|[ \t]{2})/`; `LIST_MARKER = /[-*+]|\d{1,9}[.)]/y` (sticky lastIndex); `INLINE_CONTAINERS = Set(["emphasis","strong","delete","link","linkReference"])`.
  - `nextTabStop = (column) => (Math.floor(column / 4) + 1) * 4`; `isBlank = c => c === " " || c === "\t"`.
- Core indentation/tab helpers:
  - `columnAt(source, line, offset)`: column = 0; scan line start..offset; space +1; tab jumps to `nextTabStop(column)`; other char +1; returns column (mdast columns 1-based? offsets into `source.text`).
  - `skipColumns(source, cursor, width)`: advance consuming spaces (+1) and tabs (to next tab stop, mark `insideTab` if overshoot or continue inside tab); return whether target width reached exactly/overshot? (reconstruct TS carefully: returns true when cursor reaches `column > target`? see lines 55-77; `insideTab` tracks a tab consumed partially for later `typedWhitespace`).
  - `itemContent(source, item)`: read item first child? `LIST_MARKER` at item start (sticky `lastIndex=0`), require match; marker width = len + 1? skipColumns with 1..4 rule: if spaces after marker 1-4 and content present (not blank line) use them; else marker+1? Returns Cursor to first content column; rules for code block/blank line (`itemContent` exact JS logic lines 78-104).
  - `containerEnd(source, container, line)`: quote: skip up to 3 columns from line start (must be spaces/tabs), then require `>` at cursor; advance `>` then optional one space/tab (`skipColumns(1)`); item: if line is the item's start line return after marker; otherwise consume `indent` columns via skipColumns; returns Cursor or undefined.
  - `itemIndent(source, containers, line)`: cached lazy parent indent = item content column - parent item content column? (see lines 140-156; walks containers, tracks `indent` for nested list item based on marker/content column).
- Whitespace/typing:
  - `typedWhitespace(source, containers, node)`: compute cursor at node start from container chain; special handling when at line start (offset equals lineStarts[line]): skip container markers; slice whitespace `/^[ \t]+$/` from cursor; if cursor.insideTab? remaining spaces; return span `{ start, end, column }`? (TS lines 157-176 exact).
  - `whitespaceNode(value)`: `{ type: "text", value, data: { hName: "span", hProperties: { dataLeadingWhitespace: "" } }, children: [] }` (exact key names).
  - `startsBlank(node)`: whether text value matches `/^[ \t\r\n]/`.
  - `withValue({ position: _position, ...text }, value)`: returns copy of text node without `position`, new `value`.
  - `trimmedAfterBreak(node)`: if `text`: find first `\n` (line-ending) and trim leading `/^[ \t]/` after? (see :207-227); inlineCode: trim `/^[ \t\r\n]/`; inline container: recurse first child; returns node or undefined (remove).
  - `settle(children, at, afterBreak)`: if afterBreak attempt `trimmedAfterBreak(children[at])` replace/delete; skip empty text nodes; inspect break text's tail? splice content after break and `startsBlank`; exact lines 228-235.
  - `restoreParagraph(paragraph, source, containers)`: if paragraph has no `position` return; use `typedWhitespace`; insert whitespace text nodes around typed indentation; split node values by `LINE_ENDING` matchAll, build line positions mapping offsets and columns (`start`/`end` point calculations, increments line, columns), walk parent children building new children with `withValue` slices and indentation nodes; when crossing lines, insert break nodes / text nodes, `settle` from end; update child positions; `firstInQuote`/`firstInBlock` logic; if first line typed whitespace etc unshift synthetic? Exact lines 236-312.
  - `startsWithAlertMarker(paragraph)`: first child is text matching `GITHUB_ALERT_MARKER` (from #1961; import `^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:\r?\n|$)`).
  - `visit(node, source, containers, skipFirstLine, afterBreak)`: recurse; handles `paragraph` -> restoreParagraph (skip if first line in blockquote + alert marker); inline container types recurse chain with same containers; `blockquote` push `{kind:"quote",node}`, recurse children, pop; `listItem` push `{kind:"item",node,indent:itemIndent(...)}`, recurse, pop; block nodes reset afterBreak; uses children splice/recurse safely.
- Public plugin/helpers:
  - `keepLeadingWhitespace(root: Root)`: builds `Source { text: ??? }` from root positions (last root end offset? note root children source text from `root`? TS receives `root` & uses `root.position`/children; check lines 349-361) and calls `visit` on root children; pushes redundant leading whitespace? returns root.
  - `enabledProcessors = new WeakSet<object>()`.
  - `remarkEnableLeadingWhitespace(this: object): undefined`: adds `this` to WeakSet.
  - `keepsLeadingWhitespace(processor: object): boolean`: has WeakSet.
  - `remarkKeepLeadingWhitespace(this: object): Transformer<Root>`: returns transformer that if `keepsLeadingWhitespace(this)` calls `keepLeadingWhitespace(tree)`.

## Tests

No TS test file (`packages/shared/src/markdownLeadingWhitespace.test.ts` does not exist). Issue rules: write Rust tests from code branches once unblocked (tab stops, itemContent marker/blank/code rules, containerEnd quote/item, typedWhitespace, whitespaceNode shape, trimmedAfterBreak/settle, restoreParagraph line splits/multi-line offsets, alert marker skip, nested blockquote/list, plugin WeakSet identity). TS cases: 0, Rust cases: 0 (NOT DONE until AST/plugin model exists).

## Blockers / questions

1. **mdast/unified gap:** no `Root`/`MarkdownNode` with `position`/offsets, no parser/AST pipeline; #1961's minimal `MarkdownAstNode` cannot represent positions, `hName`, or inline container recursion exactly. Decide whether to evolve `markdown_github_alerts.rs::MarkdownAstNode` (outside allowed file) or define local `MarkdownNode` (declared in scope) plus a Rust parser/transformer model; `remarkEnableLeadingWhitespace`/`keepsLeadingWhitespace` rely on JS `this` object identity/WeakSet — Rust needs an explicit processor token/handle or omit plugin functions per NOT DONE.
2. **JS regex/string semantics:** sticky `LIST_MARKER` (`/y` lastIndex), `LINE_ENDING` global matchAll including `\r\n|\r|\n`, Unicode UTF-16 vs UTF-8 offsets in mdast positions, `String.replace`/`slice` index semantics; Rust regex lacks sticky but manual cursor works; offsets must match TS UTF-16 if tests compare.
3. **`restoreParagraph` is complex positional AST mutation:** verify all position/column/offset calculations and `afterBreak`/`settle` ordering against TS lines 236-312 before coding; no existing Rust port reference for mdast position synthesis.
4. **Files:** only `rust/crates/ortres-shared/src/markdown_leading_whitespace.rs` + mod line; no Rust code written in this docs-only PR; PR uses `Refs #2115`.

— Ortres
