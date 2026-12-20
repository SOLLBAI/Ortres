# Rust port analysis: threadTitleContext (#2089 X648)

Source: `packages/provider-core/src/server/threadTitleContext.ts` (107 lines).
Target from issue: `rust/crates/ortres-provider/src/provider_core/server_thread_title_context.rs`.
Status: **BLOCKED — docs only, no Rust file added.** The standard branch `feat/2089-thread-title-context` is also checked out by another worktree (`ortres-c4b75232-979e46b441eaf391`), so this analysis is committed on the assigned system branch instead of duplicating that branch.

> The task message suggested `rust/crates/ortres-provider-core/src/thread_title_context.rs`, but no `ortres-provider-core` crate exists. The issue Files section names `rust/crates/ortres-provider/src/provider_core/server_thread_title_context.rs`.

## Dependency status

| Dependency                                             | State                                                               | Notes                                                                                                                                                                       |
| ------------------------------------------------------ | ------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #1951 X800 `packages/shared/src/assistantCitations.ts` | CLOSED / merged on `origin/main`                                    | `rust/crates/ortres-shared/src/assistant_citations.rs` provides `assistant_citations_to_plain_text`.                                                                        |
| #1188 claimed for `composerContextReferences.ts`       | CLOSED, but that issue is K44 (`question answer text and previews`) | No Rust port of `isAttachmentOnlyBootstrapPrompt` exists on `origin/main`; only a local `ATTACHMENT_ONLY_BOOTSTRAP_PROMPT` constant in `ortres-store/src/thread_search.rs`. |

## TS test run

`npx vp test run src/server/threadTitleContext.test.ts` from `packages/provider-core` passed: **5 tests passed** (2 `it.each` cases + 3 single tests).

## Why blocked

1. `formatThreadTitleContext` calls `isAttachmentOnlyBootstrapPrompt` from `packages/shared/src/composerContextReferences.ts`. That helper has no Rust port in `ortres-shared` (not in Declared Depends on), so porting the call requires either an unported dependency or copying a helper outside this issue's lines.
2. `ThreadTitleMessage.attachments` uses generated `ChatAttachment` from `@ortres/contracts`; no `ChatAttachment` generated struct exists in `rust/crates/ortres-types` (only a local mirror in `ortres-orchestration/src/command_policy/mod.rs`). Per rules, missing generated contract types belong under QUESTIONS rather than writing another copy.
3. `assistantCitationsToPlainText` is available on `origin/main` (#1951 was merged at 2026-12-19T20:01:10Z), but the base `c7ff95224` predates it; a port branch must start from current `origin/main` or merge it.

## Checklist (declarations in scope)

- [ ] `ThreadTitleMessage` — NOT DONE: attachments field requires generated `ChatAttachment` missing from `ortres-types`.
- [ ] `MAX_CONTEXT` — NOT DONE: value `8_000` stated in TS; held back with the blocked module group (no partial file).
- [ ] `MAX_MESSAGE` — NOT DONE: value `2_000`; same reason.
- [ ] `OMITTED` — NOT DONE: string `"[Earlier content truncated]\n\n"`.
- [ ] `TRUNCATED` — NOT DONE: string `"\n[Content truncated]\n"`.
- [ ] `limitTitleMessage` — NOT DONE: pure helper could be ported once type/helper approach is approved.
- [ ] `formatThreadTitleContext` — NOT DONE: blocked on unported `isAttachmentOnlyBootstrapPrompt` and `ChatAttachment`.

## Behavior notes (for the unblocked port)

- `limitTitleMessage`: JS UTF-16 code-unit lengths (`text.length`), `Math.ceil(available / 2)`, avoid splitting surrogate pairs at head/tail using charCodeAt 0xD800–0xDBFF / 0xDC00–0xDFFF, `TRUNCATED` marker, empty result if `budget <= TRUNCATED.length`.
- `formatThreadTitleContext`: attachment-only bootstrap text becomes empty text while keeping attachments; drop system/reasoning and blank-no-attachment messages; labels `ROLE.toUpperCase() + ":\n"`; citations to plain text via `assistantCitationsToPlainText`; attachment list `[Attachments: name, ...]`; context budget 8000 minus OMITTED length; selection order first user → reversed users → reversed assistants → expansion of selected user/assistant in remaining budget; attach first user's first attachment plus last 3 or 4 recent attachments; OMITTED prefix when truncated or sections dropped.

## Unblock requirements / questions

1. Port `packages/shared/src/composerContextReferences.ts` (`isAttachmentOnlyBootstrapPrompt`, `ATTACHMENT_ONLY_BOOTSTRAP_PROMPT`) or add it to Declared Depends on.
2. Generate `ChatAttachment` in `ortres-types` (or approve using a local serde attachment struct/Value representation).
3. Branch from current `origin/main` (so #1951 `assistant_citations` is present), then implement the seven declarations and port all 5 TS cases (2 `it.each` + 3 single tests) unchanged.

## Verification

Docs-only; no Rust files changed.
