# X807, X809, X1088, X820 — Rust port analysis and implementation status

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Scope: #2111 (X807), #2112 (X809), #2113 (X1088), #2115 (X820).

Branch note: the task worktree started at older local tag `v0.1.9-beta.1` (`c7ff95224`); it was fast-forwarded to `origin/main` (`60bb93274`) so the merged dependency ports are present. Only #2113's portable files are implemented; #2111/#2112/#2115 are docs-only.

| Issue | TS source | Rust target | Declared deps merged | Real status |
| --- | --- | --- | --- | --- |
| #2111 X807 | `packages/shared/src/codexMarkdownDirectives.ts` (397 lines) | `ortres-shared/src/codex_markdown_directives.rs` | #1954 PR #3249; #1955 PR #3250 | **BLOCKED** — no unified/remark/micromark/mdast-directive engine in Rust |
| #2112 X809 | `packages/shared/src/composerContextLegacy.ts` lines 308–439 | `ortres-shared/src/composer_context_legacy/upgrade_legacy_context_message.rs` | #1956 PR #3252 (`mod.rs` exists) | **BLOCKED** — `formatComposerContextReference` (#1188) not in Rust; partially taken by Kilo5 |
| #2113 X1088 | 6 small files in `packages/shared/src/` (193 lines) | `ortres-shared/src/small_shared/*` | #1971 PR #3255 (`preview.rs` exists) | **PARTIAL DELIVERED** — 4 files ported + tested; 2 files blocked |
| #2115 X820 | `packages/shared/src/markdownLeadingWhitespace.ts` (381 lines) | `ortres-shared/src/markdown_leading_whitespace.rs` | #1961 PR #3225 (`markdown_github_alerts.rs` exists) | **BLOCKED** — mdast/unified Transformer/Root pipeline and position types not in Rust |

## 1. #2113 X1088 — small shared files (implemented subset)

Location: `rust/crates/ortres-shared/src/small_shared/` (wired via `pub mod small_shared;` in `ortres-shared/src/lib.rs`). `ortres-shared` dependencies available: `regex`, `serde`, `serde_json`, `tokio` (rt/macros/sync/time/net), `url`, `time`, `sha2`.

| TS file | Rust file | Declarations | Status |
| --- | --- | --- | --- |
| `envTrampoline.ts` (32) | `small_shared/env_trampoline.rs` | `ENV`, `chdirSupport` (static cache), `supportsEnvChdir`, `envTrampoline` | **ported**; `env_trampoline` returns `Option<(String, Vec<String>)>` for the TS `{command,args}` shape; `supports_env_chdir` is async with `OnceLock<OnceCell<bool>>` running `/usr/bin/env -C / -- /bin/sh -c :`. |
| `inlineSkills.ts` (32) | `small_shared/inline_skills.rs` | `InlineSkill`, `formatProviderSkillDisplayName`, `SKILL_TOKEN_REGEX`, `matchInlineSkills` | **ported**; regex lookaheads/Unicode `\p{Sc}` are unsupported by `regex` crate, so `match_inline_skills` implements the exact `$name` scan manually using `\p{Sc}` regex per char and UTF-16 offsets; returns tuples `(start,end,&Skill,rawText)` to preserve identity. |
| `oauthCallback.ts` (34) | `small_shared/oauth_callback.rs` | `oauthCallbackUrl`, `pastedUrl` | **ported**; returns `Result<Url, String>` (TS throws); exact mismatch message `"This redirect URL does not belong to the current sign-in."`; query state/code/error counts, origin/path/credentials/hash/size checks. |
| `providerAuthReturnUrl.ts` (34) | `small_shared/provider_auth_return_url.rs` | `providerAuthReturnUrl` | **ported**; desktop schemes `ortres:`/`t3code:`/`t3code-dev:` host `app`, web loopback or `https://app.t3.codes`, `/welcome`/`/settings` path rule, allowed query keys `machine|project|checkout|environmentId|instanceId`, `/welcome#agents:<[A-Za-z0-9_-]+>` hash. |
| `errorTag.ts` (33) | `small_shared/error_tag.rs` | `isStructuralTag`, `errorTag`, `causeErrorTag` | **NOT DONE**; `causeErrorTag` takes Effect `Cause.Cause<unknown>` (no Rust Cause port); `errorTag` depends on JS `unknown`, `_tag in error`, `instanceof Error`, thrown property access and JS `typeof` over arbitrary values; no Rust equivalent in dependencies. No TS test exists. |
| `t3ProjectFile.ts` (28) | `small_shared/t3_project_file.rs` | `T3ProjectFileFromJson`, `decodeT3ProjectFile`, `parseT3ProjectFile`, `buildT3ProjectFileJsonSchema` | **NOT DONE**; `T3ProjectFile` and `T3_PROJECT_FILE_SCHEMA_URL` from `@ortres/contracts` are absent from generated `ortres-types`; `schemaJson.ts` `fromLenientJson` is not ported to `ortres-shared` (only private `ortresd/src/lenient_json.rs` and a strict subset in `task_folder.rs`); `Schema.toJsonSchemaDocument` has no Rust generator. Per rules list under QUESTIONS, do not copy types. |

Tests implemented in Rust:
- `env_trampoline`: 3 tests (reject empty/dash/`=`; trampoline with/without cwd; cache probe).
- `inline_skills`: TS `inlineSkills.test.ts` has 6 expanded cases (4 display-name names via `it.each`, 1 trimmed display name, 1 match/offsets/identity). Rust covers all inputs/expectations plus punctuation/currency branches (`$5`, `$5k`, `$5e2`, `$design!`, `$design`, `$5x`).
- `oauth_callback`: 3 branch tests (matching code/error; wrong state/origin/path/both/empty/hash; `pastedUrl` scheme handling). No TS test file.
- `provider_auth_return_url`: TS tests expand to 5 cases (2 schemes × welcome/settings assertions, 3 rejects). Rust covers both schemes, both settings/welcome paths, all 3 rejects, loopback, credentials rejection, bad hash, empty/none/invalid inputs.

Verification: `cargo fmt --check`, `cargo clippy -p ortres-shared --all-targets -- -D warnings`, `cargo test -p ortres-shared` passed (458 passed, 0 failed; 13 new small_shared tests).

## 2. #2111 X807 — `codexMarkdownDirectives.ts` (docs-only)

Dependencies verified merged:
- #1954 PR #3249: `rust/crates/ortres-shared/src/codex_artifact_templates.rs` has `CodexArtifactTemplateKind`, `CodexArtifactTemplate`, `resolve_codex_artifact_template`, `codex_artifact_template_presentation_label`, etc.
- #1955 PR #3250: `rust/crates/ortres-shared/src/codex_file_citations.rs` has `CodexFileCitationLink`, `resolve_codex_file_citation_link`, `codex_file_citation_markdown`.
- Existing `ortres-shared` dependencies: `regex`, `serde`, `serde_json`, `url`, `time`; **no markdown/unified/remark/micromark/mdast crate** (`Cargo.lock` has no `comrak`, `pulldown-cmark`, `mdast`, `micromark`, `remark`, `unified`).

### Blockers (not in Depends on)

The file is a `unified`/`remark-parse` plugin built on `micromark-extension-directive`, `mdast-util-directive`, `micromark-util-character` and `micromark-util-types`:
- `asConstruct(value: Construct | Construct[], label)`, `directiveNameGate(markerCount, name)` returns a `Construct` with `Tokenizer` effect callbacks (`effects.enter("data")`, `effects.consume(code)`, `effects.exit`, `ok`/`nok`, `effects.check`), `restrictedDirective` wraps `construct.tokenize`, `codexDirectiveSyntax()` returns an `Extension` with `text[COLON]`/`flow[COLON]` constructs. None of these micromark types/state machines exist in Rust.
- `CODEX_DIRECTIVE_SYNTAX` (extension attached to remark parse) and `CODEX_DIRECTIVE_FROM_MARKDOWN` (`directiveFromMarkdown` handlers) are remark/mdast plugin objects.
- `restoreTextDirective`/`restoreLeafDirective`/`renderFileCitation`/`renderFollowUp`/`renderArtifactTemplate` mutate mdast nodes (`MarkdownAstNode` with `type,name,value,url,attributes,position,data,children`, `hName`, `hProperties`, `children`); the port needs a full mdast AST + parser + transform loop (`unified().use(remarkParse).use(codexDirectives)`); `ortres-shared` has only the small local `MarkdownAstNode` in `markdown_github_alerts.rs` (no position/attributes/hName and no parser).
- `renderFileCitation` guards `insideLink`; `renderFollowUp` requires prompt/textContent trim; `renderArtifactTemplate` uses `resolveCodexArtifactTemplate` else leaf restore and sets `data.hName = "div"`, `hProperties` with `dataCodexArtifactTemplate`; `sourceForNode` relies on mdast `position.start/end.offset`; `sourceForDirective` builds `prefix + label + attrs JSON` with exact JSON formatting.
- `collectDirectiveMatches` scans `data.codexFileCitationMarkdown`, `data.codexArtifactTemplate`, `data.codexFollowUp` and `labelRange` first/last child offsets; `renderDirectiveMatches` sorts desc by start, slices `labelRange` or calls callback; `renderCodexInlineDirectivesAsMarkdown` skips if no `:file-citation`/`:followup`; `renderCodexDirectivesForCopy` also checks `::artifact-template`; `splitCodexArtifactTemplateMarkdown` splits artifact cards with `sourceOffset`.
- Tests: `codexMarkdownDirectives.test.ts` has 11 test declarations (many `it.each` expand further) covering file citation link positions, artifact block metadata, unrelated colon syntax (`10:30`, `:::note`, extra suffix), malformed literal, roundtrip Windows/UNC/%5C/`~`/`100% #1?`/`./` paths, ampersand entity, follow-up markdown label, excluded syntaxes, `split` 3 segments with `sourceOffset: 8`, code examples staying markdown, copy adapters.

**Verdict:** blocked on missing markdown/unified pipeline; do not stub micromark tokenizers/AST. Pure helpers like `directiveNameEnds` (needs `markdownLineEnding`/unicodePunctuation/Whitespace semantics) are small but cannot establish the declarations without the parser objects. Docs-only.

## 3. #2112 X809 — `composerContextLegacy.ts` lines 308–439 (docs-only; Kilo5 partial)

- Dependency #1956 merged (PR #3252): `rust/crates/ortres-shared/src/composer_context_legacy/mod.rs` exists (824 lines) with `PLACEHOLDER`, `REVIEW_TOKEN`, `UpgradedLegacyContext`, `ParsedEntry`, `is_review_comment_context_record`, `is_legacy_context_records`, `parse_entries`, `inline_terminal_label`, `legacy_id`, `terminal_record`, `parse_source`, `element_record`, `preview_record`, `unescape_attribute`, `review_record`, `strip_trailing`, `replace_review_blocks`.
- TS lines 308–439 declare `upgradeLegacyContextMessage` plus locals `terminalEntries`, `elementEntries`, `previewBodies`, `reviews`, `reviewToken`, `reviewTokenPattern`, `trailingReviewTokenPattern`, etc. It imports `formatComposerContextReference` from `composerContextReferences.ts` (#1188 listed as already available).
- **Blocker:** grep across `rust/crates` finds no `formatComposerContextReference`/`composer_context_reference` port. Also `composerContextLegacy.test.ts` has 23 test declarations (with `it.each` expansions more) using Effect/Schema fixtures; the target file `upgrade_legacy_context_message.rs` and any `mod` line are not present on main. Because Kilo5 is already partially taking #2112, this analysis does not modify it; full port needs the missing reference formatter port and coordination with Kilo5's branch.
- Additional port details: `reviewToken` doubles itself while `text.includes(reviewToken)` to avoid literal U+E000 collisions; regex patterns constructed from token; trailing tokens only peeled when `TRAILING_PREVIEW`/`TRAILING_ELEMENT`/`TRAILING_TERMINAL` precedes; preview/element/terminal loops return original `{text, records: []}` on invalid entry; terminals mapped then filtered; placeholders replaced in order, extra placeholders dropped; unplaced terminals located by `inlineTerminalLabel` using Unicode `\p{L}\p{N}\p{M}` boundary checks around label (Rust regex supports `\p{L}`/`\p{N}`/`\p{M}`, but boundary logic and slicing UTF-16/char indices must match); `body.trimEnd()`; appended order terminals (unplaced), elements, previews, appended reviews; atomic conversion check `isLegacyContextRecords(records)`; returns `UpgradedLegacyContext { text, records }`.

**Verdict:** blocked on missing `formatComposerContextReference`; docs-only.

## 4. #2115 X820 — `markdownLeadingWhitespace.ts` (docs-only)

- Dependency #1961 merged (PR #3225): `rust/crates/ortres-shared/src/markdown_github_alerts.rs` exists with `GITHUB_ALERT_MARKER` (`^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:\r?\n|$)`) and a minimal `MarkdownAstNode { r#type, value, data, children }` (no position, no hName/hProperties beyond alerts).
- TS imports `type { Root } from "mdast"` and `type { Transformer } from "unified"` (lines 1-2); **no mdast/unified crate or AST with positions exists in Rust** (`Cargo.lock` has no markdown parser). The file exports helper functions plus `remarkEnableLeadingWhitespace`, `keepLeadingWhitespace` behavior over `Root` nodes; declarations in scope list: `MarkdownPoint`, `MarkdownNode`, `Container` (`quote`/`item` with node+indent/`indent`), `Cursor` (`offset,column,insideTab`), `Source` (`text,lineStarts`), `LINE_ENDING = /\r\n|\r|\n/g`, `MAY_KEEP_WHITESPACE = /(?:^|[\r\n])[ \t]|>(?:\t|[ \t]{2})/`, `LIST_MARKER = /[-*+]|\d{1,9}[.)]/y`, `INLINE_CONTAINERS = {emphasis,strong,delete,link,linkReference}`, `nextTabStop = (floor(col/4)+1)*4`, `isBlank`, `columnAt` (tab stops), `skipColumns` (splits tabs via `insideTab`), `itemContent` (sticky lastIndex LIST_MARKER, 1-4 column content vs code/blank line rules), `containerEnd` (quote up to 3 columns then `>` + optional space; item on same line; indent via skipColumns), `itemIndent` (cached lazy parent - content column), `typedWhitespace` (cursor from containerEnd, start line offset special, slice whitespace `/^[ \t]+$/`, insideTab remaining spaces), `whitespaceNode` (text span with `data.hName="span"`, `hProperties.dataLeadingWhitespace`, empty children value), `startsBlank` `/^[ \t\r\n]/`, `withValue` (drop position), `trimmedAfterBreak` (text `/^[ \t]/` trim, inlineCode `/^[ \t\r\n]/` trim, inline container recurse head), `settle` (afterBreak trim, skip empty text, splice content break/startsBlank), `restoreParagraph` (typed wrapper, inserted Set, indentation whitespaceNode, split by line endings matchAll, line diffs, withValue slice+indentation, walk parent children building line positions, break increments line typed, inline containers walk, settle from end, first line typed check/unshift), `startsWithAlertMarker` (first child text `GITHUB_ALERT_MARKER.test`), `visit` (paragraph restoreParagraph skipFirstLine `firstInQuote && alertMarker`, inner chain root/list same, blockquote +quote, listItem +item node, recurse). The rest of the file (processor WeakSet plumbing / `remarkEnableLeadingWhitespace` / `remarkKeepLeadingWhitespace`) also depends on remark plugin state.
- **Blocker:** `mdast`/`unified` Root/Transformer and node positions; no TS tests (`markdownLeadingWhitespace` has no test file), write branch tests once AST/plugin model exists. Regex `LINE_ENDING`/`MAY_KEEP_WHITESPACE` port to `regex`, but sticky LIST_MARKER (`/y`) and JS `RegExp.test`/lastIndex state need manual cursor handling; UTF-16 vs byte offsets matter for mdast offsets.
- Existing light analysis comment on #2115 points to PR #3390 (`docs/rust-drafts/x858-x859-x820-analysis.md`).

**Verdict:** blocked on mdast/unified pipeline; docs-only.

## 5. Questions / follow-ups

1. #2113 blocked pieces: regenerate/route `T3ProjectFile` + `T3_PROJECT_FILE_SCHEMA_URL` into `ortres-types` and port `fromLenientJson` to `ortres-shared` (or approve reusing a shared lenient parser); define a Rust representation for `Cause`/dynamic JS error in `errorTag` (Effect `Cause` port needed).
2. #2111/#2115: decide whether Rust will get a markdown AST/remark-compatible plugin crate or whether these ports host a local mdast-compatible AST/Transformer (including `position` offsets and `data.hProperties`) before porting tokenizer/plugins. Without that, tokenizer/AST-dependent code must remain NOT DONE.
3. #2112: port `composerContextReferences.ts` (`formatComposerContextReference`) first or coordinate with Kilo5's partial work before adding `upgrade_legacy_context_message.rs`; tests are 23 declarations plus `it.each` expansions.
4. Files layout: #2113 code was placed under `small_shared/` per task instruction (`rust/crates/ortres-shared/src/small_shared/*`) with `small_shared/mod.rs` wired in `ortres-shared/src/lib.rs`; issue text lists root filenames (`env_trampoline.rs`, etc.). If root placement is required, move files without changing APIs.

— Ortres
