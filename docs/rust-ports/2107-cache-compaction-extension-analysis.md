# #2107 X772 — Pi cacheCompactionExtensionSource analysis

Source: `packages/provider-pi/src/server/cacheCompactionExtensionSource.ts` (197 lines)
Tests: `packages/provider-pi/src/server/cacheCompactionExtensionSource.test.ts` (7 cases)
Target: `rust/crates/ortres-provider/src/provider_pi/server_cache_compaction_extension_source.rs` + root `#[path]` module line in `rust/crates/ortres-provider/src/lib.rs`
Branch: `feat/2107-cache-compaction-extension` (single issue)

## Dependency status

- #1934 (X776 `gatewayExtensionSource.ts`): CLOSED. `src/provider_pi/server_gateway_extension_source.rs` exists and exports `T3_GATEWAY_PROVIDER_ENV`; imported as `crate::server_gateway_extension_source::T3_GATEWAY_PROVIDER_ENV` (the crate declares provider_pi files at root via `#[path]`).
- Ready, not blocked.

## Declaration checklist

| TS declaration | Rust | Status |
| --- | --- | --- |
| `PI_T3_COMPACTION_KEEP_TURNS` | `PI_T3_COMPACTION_KEEP_TURNS` | ported (2) |
| `PI_T3_COMPACTION_MIN_OUTPUT_TOKENS` | `PI_T3_COMPACTION_MIN_OUTPUT_TOKENS` | ported (8192) |
| `PI_T3_COMPACTION_INSTRUCTION` | `PI_T3_COMPACTION_INSTRUCTION` | ported (exact 1219-char JS string) |
| `PI_T3_CACHE_COMPACTION_SNIPPET` | `PI_T3_CACHE_COMPACTION_SNIPPET` | ported (exact 8456-char evaluated TS template string) |
| `COMPACTION_KEEP_TURNS` | `COMPACTION_KEEP_TURNS` | ported |
| `COMPACTION_MIN_OUTPUT_TOKENS` | `COMPACTION_MIN_OUTPUT_TOKENS` | ported |
| `COMPACTION_INSTRUCTION` | `COMPACTION_INSTRUCTION` | ported |
| `PREFIX_MISMATCH` | `PREFIX_MISMATCH` | ported |
| `isManagedModel` | `is_managed_model` | ported (explicit env provider argument) |
| `requestShape` | `request_shape` | ported |
| `extendsRequest` | `extends_request` | ported |
| `ProjectedEntry` | `ProjectedEntry` | ported (`source_entry`/`messages` as JSON values) |
| `keptBoundaryIndex` | `kept_boundary_index` | ported |
| `compactionFileLists` | `compaction_file_lists` | ported (returns `(read_files, modified_files, text)`) |
| `registerT3CacheCompaction` | `register_t3_cache_compaction` | ported over explicit `ExtensionApi`/`CompactionContext` (Pi ExtensionAPI/modelRegistry/sessionManager are not Rust modules; adapted from unported Pi runtime service) |

Extra public types model parts of the snippet's inline/external shapes: `Model` (ctx.model), `AbortSignal` (event.signal), `CompactPreparation` (event.preparation), `CompactEvent` (event), `StreamSimpleRequest` / `StreamSimpleResponse` (streamSimple request/result), `CompactionContext` (ctx), `ExtensionApi` (ExtensionAPI registration surface).

## Behavior / test checklist

- [x] `PI_T3_CACHE_COMPACTION_SNIPPET` is the exact evaluated TS template (constants, JSON-encoded instruction, T3_GATEWAY_PROVIDER_ENV, helpers, registration)
- [x] last managed request recorded by `before_provider_request`
- [x] compaction request = last request messages + one user instruction (custom instructions appended with `Additional focus:`)
- [x] `reasoning` only when model.reasoning and thinkingLevel != "off"
- [x] max output tokens = min(maxTokens, contextWindow - tokensBefore - ceil(instruction UTF-16 length / 4)); requires >= 8192
- [x] prefix extension check ignores messages/max_tokens/max_completion_tokens; on mismatch/signal/stopReason/toolCall -> falls back to Pi
- [x] kept boundary keeps last 2 assistant turns and the user prompt that opened the oldest
- [x] file lists merge prior compaction details + read/write/edit tool calls before boundary, remove modified from read, sort, render `<read-files>` / `<modified-files>` sections
- [x] errors/abort return `{cancel:true}` on abort, undefined otherwise; empty summary falls back
- [x] 7 TS test cases ported 1:1 (2 behavior tests + 5 `it.each` fallback cases)

Verification:
- `cargo fmt -p ortres-provider -- --check`
- `cargo clippy -p ortres-provider --all-targets -- -D warnings`
- `cargo test -p ortres-provider server_cache_compaction_extension_source` (8 tests: 7 TS cases + snippet exactness)
- `cargo test -p ortres-provider`
