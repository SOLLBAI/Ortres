# Rust port analysis: CursorAgentSdkWorkerProtocol (#2090 X654)

Source: `packages/provider-cursor/src/server/CursorAgentSdkWorkerProtocol.ts` (309 lines).
Target from issue: `rust/crates/ortres-provider/src/provider_cursor/server_cursor_agent_sdk_worker_protocol.rs`.
Branch: `feat/2090-cursor-worker-protocol` (single issue only).
Status: **BLOCKED — docs only, no Rust file added.**

> Note: the task message suggested `rust/crates/ortres-provider-cursor/src/...`, but that crate does not exist in the workspace. The issue's own Files section names `rust/crates/ortres-provider/src/provider_cursor/server_cursor_agent_sdk_worker_protocol.rs`, which is the existing `provider_cursor` module location.

## Dependency status

| Dependency                                              | State  | Notes                                                                                                                                                                                                                    |
| ------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| #1922 X670 `packages/provider-cursor/src/server/sdk.ts` | CLOSED | `rust/crates/ortres-provider/src/provider_cursor/server_sdk.rs` exists with `CursorSdkErrorKind`, `CursorSdkError { message, kind, class }`, `tag_cursor_sdk_error`, `get_cursor_sdk_error_kind`, `is_cursor_sdk_error`. |

## Why blocked

The file imports types that are not present in the Rust tree and are not part of the declared dependency:

- `@cursor/sdk`: `AgentMessage`, `AgentOptions`, `InteractionUpdate`, `RunResult`, `SDKUserMessage`, `SendOptions`, `SteerAckOutcome`.
- `./CursorAgentSdk.ts`: `CursorAgentSdkOpenInput`, `CursorAgentSdkProtocolLogEvent`, `CursorAgentSdkTextGenerateInput`, `CursorContextUsage`. That module is not ported and is not in Depends on.
- `@ortres/contracts` generated types: `ThreadId`, `OrchestrationV2ProviderSession` are missing from `rust/crates/ortres-types`.

Additional JS-specific type-model decisions are required before a faithful port:

- `SerializedWorkerError` serializes arbitrary thrown values via `Reflect.get` (safe property access that can throw), `String(value)` coercion fallback `"[Unserializable error]"`, circular detection via `Set<object>`, recursion depth 8 returning `{ name: "Error", message: "[Circular error cause]" }`, and optional `code`, `status`, `sdkErrorKind`, `cause`. Rust has no arbitrary JS object/`Error` without choosing a representation (e.g. a local worker error struct or `serde_json::Value` + error metadata). `deserializeWorkerError` must then rebuild that representation and tag `sdkErrorKind`.
- `jsonReplacer` handles JS `bigint` (decimal string) and `Uint8Array` (base64 via `Buffer.from(...).toString("base64")`); `serde_json::Value` has neither, and the port needs a dedicated representation or base64 dependency decision.
- `serializeRunResult`/`deserializeRunResult` spread the external SDK `RunResult` type (`Omit<RunResult, "error">`); all fields of that SDK type are unknown from this scope.
- `CursorWorkerRequest` is a 13-variant discriminated union containing `AgentOptions`, `SDKUserMessage`, `SendOptions`, `CursorAgentSdkTextGenerateInput`; `CursorWorkerMessage` is an 8-variant union containing `InteractionUpdate`, `CursorAgentSdkProtocolLogEvent`, `SerializedRunResult`. Without those imported types their Rust serde shapes cannot be defined without copying missing/external types.

## Checklist (declarations in scope)

- [ ] `SerializedBackgroundShellEvent` — NOT DONE: blocked on shared message types/port model.
- [ ] `SerializedWorkerError` — NOT DONE: blocked on JS arbitrary-error serialization model.
- [ ] `SerializedRunnerFailure` — NOT DONE: depends on `SerializedWorkerError`.
- [ ] `SerializedRunResult` — NOT DONE: requires external `@cursor/sdk` `RunResult` shape.
- [ ] `CursorWorkerRequest` — NOT DONE: requires `AgentOptions`, `SDKUserMessage`, `SendOptions`, `CursorAgentSdkOpenInput`, `CursorAgentSdkTextGenerateInput`, `ThreadId`, `OrchestrationV2ProviderSession`.
- [ ] `CursorWorkerResponsePayload` — NOT DONE: requires `AgentMessage`, `SteerAckOutcome`, `CursorContextUsage`, `SerializedRunResult`.
- [ ] `CursorWorkerMessage` — NOT DONE: requires `InteractionUpdate`, `CursorAgentSdkProtocolLogEvent`.
- [ ] `MAX_ERROR_CAUSE_DEPTH` — NOT DONE: would be simple constant `8`, but the file's declarations are blocked as a group; no partial file was added.
- [ ] `safeGetProperty` — NOT DONE: JS `Reflect.get` with try/catch semantics; needs error/value model.
- [ ] `safeErrorString` — NOT DONE: JS `String(value)` coercion/fallback; needs error/value model.
- [ ] `serializeWorkerError` — NOT DONE: depends on above.
- [ ] `deserializeWorkerError` — NOT DONE: depends on local worker error model.
- [ ] `serializeRunResult` — NOT DONE: depends on `RunResult`.
- [ ] `deserializeRunResult` — NOT DONE: depends on `RunResult`.
- [ ] `jsonReplacer` — NOT DONE: requires bigint/Uint8Array representation.
- [ ] `encodeWorkerFrame` — NOT DONE: depends on frame types/replacer.
- [ ] `decodeWorkerFrame` — NOT DONE: returns unknown; depends on frame/JSON parse model.

## Tests

There is no `CursorAgentSdkWorkerProtocol.test.ts` in the repository. No Rust tests were added because no Rust implementation could be written under the port rules. Once unblocked, write one branch test per declaration branch using values from the code (e.g. `MAX_ERROR_CAUSE_DEPTH = 8`, `"[Unserializable error]"`, `"[Circular error cause]"`, `"Error"`, frame trailing `"\n"`).

## Verification

Docs-only; no Rust files changed, so no `cargo` verification applies. `git diff --stat origin/main` contains only this analysis file.

## Unblock requirements / questions

1. Decide whether to port `CursorAgentSdk.ts` and define/import the `@cursor/sdk` types (`AgentMessage`, `AgentOptions`, `InteractionUpdate`, `RunResult`, `SDKUserMessage`, `SendOptions`, `SteerAckOutcome`, `CursorAgentSdkOpenInput`, `CursorAgentSdkProtocolLogEvent`, `CursorAgentSdkTextGenerateInput`, `CursorContextUsage`).
2. Generate `ThreadId` and `OrchestrationV2ProviderSession` in `ortres-types` from `packages/contracts`.
3. Choose the Rust representation for JS worker messages/errors (serde structs with tagged enums vs `serde_json::Value` with helpers), including bigint/Uint8Array encoding (base64) and circular-cause/depth-8 behavior.
4. Existing combined docs analysis for #2090–#2099 is `docs/rust-ports/2090-2099-cursor-grok-analysis.md` on branch `docs/2090-2099-cursor-grok-analysis` (PR #3409); this issue-specific file adds the declaration checklist for #2090.
