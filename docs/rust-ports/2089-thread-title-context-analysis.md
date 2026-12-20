# 2089 X648 threadTitleContext analysis

Source: `packages/provider-core/src/server/threadTitleContext.ts` (107 lines).
Target: `rust/crates/ortres-provider/src/provider_core/server_thread_title_context.rs`.

## Dependency status

| Dependency | Status |
|---|---|
| #1951 X800 assistantCitations | Done/merged (PR #3338, on `origin/main`); `assistant_citations_to_plain_text` exists in `rust/crates/ortres-shared/src/assistant_citations.rs`. |
| `composerContextReferences.ts` (listed "covered by #1188") | **Not ported**: no `isAttachmentOnlyBootstrapPrompt` / `ATTACHMENT_ONLY_BOOTSTRAP_PROMPT` helper in Rust (only a SQL-side copy in `ortres-store/src/thread_search.rs` used for search triggers). |

Base note: the worktree checkout (`c7ff95224`) predates PR #3338; branch `feat/2089-thread-title-context` was reset to `origin/main` (`94c1cacc2`) so the merged #1951 port is present. #2087 was skipped (Kilo 8 on it).

## Ported

`rust/crates/ortres-provider/src/provider_core/server_thread_title_context.rs` + `pub mod server_thread_title_context;` in `provider_core/mod.rs`:
- `ThreadTitleMessageRole` + `ThreadTitleMessage` (`attachments` as `Option<Vec<Value>>`; `ChatAttachment` is not standalone in `ortres-types`).
- Constants: `MAX_CONTEXT = 8_000`, `MAX_MESSAGE = 2_000`, `OMITTED = "[Earlier content truncated]\n\n"`, `TRUNCATED = "\n[Content truncated]\n"`.
- `limit_title_message(text, budget)`: exact UTF-16 code-unit length/slicing semantics of JS, `budget <= TRUNCATED.length` → empty, head/tail split with `Math.ceil`, high-surrogate head boundary decrement, low-surrogate tail boundary decrement (`TRUNCATED` length 21).

## NOT DONE

- `format_thread_title_context` — calls `isAttachmentOnlyBootstrapPrompt` (`composerContextReferences.ts`), which has no Rust port. Per #967 rules stopped at that call. Also uses `assistant_citations_to_plain_text` (available).
- Remaining 3 TS cases from `formatThreadTitleContext` (attachment bootstrap, scope change with long assistant output, long user message truncation) are not ported because the function is omitted.

## Tests

- TS cases: 4 (1 `it.each` with 2 rows + 3 `it`); Rust cases: 5.
  - Ported: `cuts_both_ends_of_a_long_message_without_splitting_an_emoji` (exact same input/expected).
  - Branch tests: fits budget, budget <= TRUNCATED length, high-surrogate head boundary, role labels.
  - NOT DONE: 3 `formatThreadTitleContext` cases (see above).

Verify: `cargo fmt --check`, `cargo clippy -p ortres-provider --all-targets -- -D warnings`, `cargo test -p ortres-provider server_thread_title_context` (5 pass).

## Unblocking

Port `isAttachmentOnlyBootstrapPrompt`/`ATTACHMENT_ONLY_BOOTSTRAP_PROMPT` (and `stripAttachmentOnlyBootstrapPrompt`) from `composerContextReferences.ts` into Rust, then port `format_thread_title_context` and the remaining 3 tests.
