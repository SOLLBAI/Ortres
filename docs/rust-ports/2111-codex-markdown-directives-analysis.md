# #2111 X807 — codexMarkdownDirectives analysis

Source: `packages/shared/src/codexMarkdownDirectives.ts` (397 lines)
Tests: `packages/shared/src/codexMarkdownDirectives.test.ts` (30 cases)
Target: `rust/crates/ortres-shared/src/codex_markdown_directives.rs` + `pub mod codex_markdown_directives;` in `rust/crates/ortres-shared/src/lib.rs`
Branch: `feat/2111-codex-markdown-directives` (single issue)

## Dependency status

- #1954 (X804 `codexArtifactTemplates.ts`): CLOSED; `codex_artifact_templates.rs` present.
- #1955 (X806 `codexFileCitations.ts`): CLOSED; `codex_file_citations.rs` present.
- Ready, not blocked.
- TS test run attempt (`npx vp test run src/codexMarkdownDirectives.test.ts` from `packages/shared`) failed before collecting tests because this worktree has no installed workspace packages (`Cannot find package 'vite-plus/test'`); the expected values come from the committed test file.

## Parser substitution

The TS module uses `unified`/`remark-parse`/`micromark-extension-directive`/`mdast-util-directive`; the Rust workspace has no Markdown parser crate and only this file + lib.rs may change. The port therefore includes a focused directive-aware Markdown parser covering the exact constructs used by the module and its tests (paragraphs, `- ` lists, links, code spans, backslash escapes, inline `:name[label]{attrs}` directives, block `::artifact-template{...}` leaf directives, UTF-16 source offsets, attribute entity decoding with literal backslashes). AST node shapes match the TS `MarkdownAstNode` interface; positions use UTF-16 offsets like JS strings.

## Declaration checklist

| TS declaration | Rust | Status |
| --- | --- | --- |
| `COLON`, `DASH`, `UNDERSCORE` | same | ported |
| `CODEX_FILE_CITATION_NAME`, `CODEX_FOLLOW_UP_NAME`, `CODEX_ARTIFACT_TEMPLATE_NAME` | same | ported |
| `MarkdownPosition`, `MarkdownAstNode`, `MarkdownFile` | same (+ inline `MarkdownPoint`, `MarkdownAstNodeData`) | ported |
| `CodexArtifactTemplateMarkdownSegment` | enum with both variants | ported |
| `asConstruct` | `as_construct` | ported |
| `directiveNameEnds` | `directive_name_ends` | ported |
| `directiveNameGate` | `directive_name_gate` | ported |
| `restrictedDirective` | `restricted_directive` | ported |
| `codexDirectiveSyntax` | `codex_directive_syntax` | ported |
| `CODEX_DIRECTIVE_SYNTAX` | `CODEX_DIRECTIVE_SYNTAX` | ported |
| `CODEX_DIRECTIVE_FROM_MARKDOWN` | `CODEX_DIRECTIVE_FROM_MARKDOWN` | ported |
| `sourceForNode` | `source_for_node` | ported |
| `textContent` | `text_content` | ported |
| `sourceForDirective` | `source_for_directive` | ported |
| `restoreTextDirective` | `restore_text_directive` | ported |
| `restoreLeafDirective` | `restore_leaf_directive` | ported |
| `renderFileCitation` | `render_file_citation` | ported |
| `renderFollowUp` | `render_follow_up` | ported |
| `renderArtifactTemplate` | `render_artifact_template` | ported |
| Extra TS declarations (used by tests/consumers): `transformCodexDirectives`, `attachCodexDirectives`, `remarkCodexDirectives`, `parseCodexMarkdown`, `DirectiveMatch`, `collectDirectiveMatches`, `renderDirectiveMatches`, `renderCodexInlineDirectivesAsMarkdown`, `renderCodexDirectivesForCopy`, `splitCodexArtifactTemplateMarkdown` | snake_case equivalents; `remark_codex_directives` is a const fn pointer alias | ported |

## Test checklist

- [x] `remarkCodexDirectives`: citation link + position, artifact template semantic metadata, 4 unrelated colon cases, 3 malformed supported directive cases (9 cases)
- [x] `renderCodexDirectivesForCopy` + `renderCodexInlineDirectivesAsMarkdown`: 6 path round trips each + entity-like ampersand each (14 cases)
- [x] native adapters: follow-up labels, 3 excluded citation syntaxes, artifact card split, malformed/code examples (6 cases)
- [x] directive copy adapter (1 case)
- [x] TS cases: 30, Rust cases: 30

Verification:
- `cd rust && cargo fmt --check`
- `cd rust && cargo clippy -p ortres-shared --all-targets -- -D warnings`
- `cd rust && cargo test -p ortres-shared codex_markdown_directives` (30 passed)
- `cd rust && cargo test -p ortres-shared`

## Known self-check notes

- Markdown AST node type literals `root`, `list`, `listItem`, `inlineCode` come from the remark/mdast output shape required by the transform; they are not spelled in the TS source because remark creates them.
- Named HTML entity decoding table (`amp`, `lt`, `gt`, `quot`, `apos`, `nbsp`) mirrors remark's attribute value decoding so the ampersand regression case keeps `&copy;` literal after `&amp;` decode.
- `to_string` fields replace template literals; all TS-origin strings in the module (directive names, `Missing ... directive construct`, `dataCodexArtifactTemplate`, `true`, `div`, `span`, `text`, `link`, `paragraph`, `textDirective`, `leafDirective`, `linkReference`, `prompt`, etc.) are copied verbatim.
