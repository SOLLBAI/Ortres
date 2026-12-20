# #2050 X369 — provider/DocumentText.ts

Branch: `feat/2050-document-text` (single issue)  
Result: **implemented** — all declarations ported with 8 branch tests.

## Dependency status

| Dependency                            | Issue                                                  | GitHub | Actual Rust state                                                                                                                                                                                                                                                                                                                                                         |
| ------------------------------------- | ------------------------------------------------------ | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| HostProcess                           | #1944                                                  | CLOSED | `ortres_shared::host_process` provides `executable_path()`, `is_executable()`, `environment()`. Used by `make()`.                                                                                                                                                                                                                                                         |
| `__document-text` sidecar CLI handler | `apps/server/src/binMain.ts` / `documentTextWorker.ts` | —      | **Not ported** (outside this file). `DocumentText.ts` spawns the configured executable with `"__document-text", path, ".<extension>"`; this port keeps that exact process boundary and is fully testable with an injected runner. Runtime extraction requires the sidecar subcommand to exist in the executable (future binMain/worker port) or a caller-provided runner. |

Note: an earlier batch PR #3411 recorded #2050 as docs-only blocked on the sidecar CLI. The service in this issue does not call Rust symbols from that CLI; it only spawns a subprocess, so the module itself is ported per the issue's Depends-on (#1944 only).

## Checklist

- [x] Read `apps/server/src/provider/DocumentText.ts` (126 lines) and the spawned worker boundary.
- [x] Checked #1944 merged (`ortres_shared::host_process`).
- [x] Created `rust/crates/ortresd/src/provider/document_text.rs`.
- [x] Added `#[path = "document_text.rs"] pub mod document_text;` inside `mod provider` in `main.rs`.
- [x] Ported every declaration in scope.
- [x] Wrote 8 Rust tests from the code branches (no TS test exists).
- [x] `cargo test -p ortresd`: 1452 passed, 0 failed, 5 ignored (+ report bin 11 passed).
- [x] `cargo clippy -p ortresd --all-targets -- -D warnings` clean.
- [x] `rustfmt --edition 2024 --check` clean.

## Declarations in scope

| Declaration                | Rust name                     | Status                                                                                                                                 |
| -------------------------- | ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `extensions`               | `EXTENSIONS`                  | ported — `docx, xlsx, pptx, odt, ods, odp, rtf, epub, ipynb`.                                                                          |
| `DocumentTextError`        | `DocumentTextError`           | ported — serde struct `{ operation: "extract", path, extension, cause }`, `message()` = `Failed to extract <extension> document text.` |
| `resolveExtractedTextPath` | `resolve_extracted_text_path` | ported — async; last dot segment lowercased, supported extension + existing `<path>.txt` -> `Some`, otherwise `None`.                  |
| `DocumentText`             | `DocumentText`                | ported — service struct with `ensure(path)` returning `Option<String>` (errors swallowed -> `None`).                                   |
| `make`                     | `make`                        | ported — reads `host_process::executable_path()`, `is_executable()`, `environment()`; returns service.                                 |
| `layer`                    | `layer`                       | ported — `make()`.                                                                                                                     |

## Implementation details

- **Extraction:** `ensure` filters extensions, returns an existing sidecar immediately, then single-flights per path (`tokio::sync::Mutex` per path, matching Effect Cache TTL 0 in-flight dedup). `extract` holds a 2-permit semaphore around the whole extraction (DOCX worker memory cap comment preserved).
- **Failure memory:** `failed` map capped at 1024 entries (FIFO eviction); failure blocks retries for 1,000 ms; exit code `2` records `Infinity` (never retried). Warning logs `Document text extraction failed.`.
- **Input guards:** sidecar exists -> return it; file > 16 * 1024 * 1024 bytes -> skip; stat errors -> error (swallowed by `ensure`).
- **Child process:** args are `["__document-text", path, ".<extension>"]`, prefixed by `entry` when `is_executable` is false; env starts from HostProcess environment, then `ELECTRON_RUN_AS_NODE=1` and `NODE_OPTIONS="${NODE_OPTIONS ?? ""} --max-old-space-size=192"`; timeout 15,000 ms; stdout max 4 MiB + 1024; UTF-8 lossy decoding; `kill_on_drop` on timeout.
- **Sidecar write:** `${sidecar}.${attempt++}.part` written then renamed to `${path}.txt`; pending `.part` is always force-removed after the attempt.
- **Rust adaptations:** no `import.meta.url`; `entry` defaults to the executable path (Rust binary is self-contained). `Clock` is an injected `Fn() -> u64` private seam with `SystemTime` in `make`. `ChildProcessSpawner` is the real tokio child process with a private runner seam for tests.

## Tests (TS cases: 0, Rust cases: 8)

1. `document_text_error_message_uses_operation_and_extension` — error message branch.
2. `resolve_extracted_text_path_checks_extension_and_sidecar` — unsupported extension, missing sidecar, present sidecar (uppercase extension), no extension.
3. `ensure_skips_unsupported_extensions_and_existing_sidecars` — domain gate + sidecar short-circuit without spawning.
4. `ensure_extracts_writes_sidecar_cleans_part_and_builds_child_env` — success branch: sidecar content, no `.part` left, args/env/timeout/maxBuffer values, NODE_OPTIONS append.
5. `non_executable_runs_entry_before_the_document_text_command` — non-executable entry prefix and empty NODE_OPTIONS prefix.
6. `skips_files_larger_than_sixteen_mebibytes_without_spawning` — 16 MiB + 1 file guard.
7. `retries_failed_extractions_after_one_second_and_logs_warning` — failed map TTL: blocked at +999 ms, retried at +1001 ms.
8. `exit_code_two_blocks_retries_forever` — exit code 2 records permanent failure.

## Questions

- The `__document-text` sidecar handler (`binMain.ts` / `documentTextWorker.ts`) is a separate runtime port; `make()` invokes it via the executable and its absence only affects live extraction, not this service's compilation or branch behavior.
- `entry` derivation from `import.meta.url` has no Rust equivalent; `make()` uses `executable_path()` for both executable and entry. Callers needing a separate script entry can use the private test seam until a bundled entry API exists.
