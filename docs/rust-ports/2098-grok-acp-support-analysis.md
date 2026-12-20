# Rust port analysis: Grok acpSupport (#2098 X682)

Source: `packages/provider-grok/src/server/acpSupport.ts` (233 lines).
Target from issue: `rust/crates/ortres-provider/src/provider_grok/server_acp_support.rs`.
Branch: `feat/2098-grok-acp-support` (single issue only).
Status: **BLOCKED — docs only, no Rust file added.**

## Dependency status

| Dependency                  | State  | Notes                                |
| --------------------------- | ------ | ------------------------------------ |
| #1944 X794 `HostProcess.ts` | CLOSED | `ortres-shared` host_process exists. |

## TS test run

`npx vp test run src/server/acpSupport.test.ts` from `packages/provider-grok` passed: **8 tests passed** (2 `grokAcpSpawnArgs` cases + 6 `applyGrokAcpModelSelection` cases).

## Why blocked

The issue marks these imports as already available, but they are absent from current `origin/main`:

1. `packages/provider-acp/src/server/AcpSessionRuntime.ts` (claimed covered by #1202): `AcpSessionRuntime`, `AcpSessionRuntimeOptions`, `AcpSpawnInput`, `AcpSessionRuntime.layer`, `setSessionModel`, `Service` are not ported; only `acp_tool_call_emission.rs` mentions it in a comment.
2. `packages/provider-grok/src/server/xaiAcpExtension.ts` (claimed covered by #1214/#1213/#1212): `makeXAiPromptCompletionRuntime` is not ported; `rust/crates/ortres-provider/src/provider_grok/` only contains `server_probe_environment.rs`.
3. `packages/shared/src/model.ts` `normalizeModelSlug` is not in `rust/crates/ortres-provider/src/provider_options.rs` (no Rust `normalize_model_slug`).
4. Generated contracts `ProviderApprovalOption`, `ProviderDriverKind`, `RuntimeMode` from `@ortres/contracts` are not generated in `ortres-types`; `GrokSettings` (only `binaryPath` picked) is also unported.
5. `EffectAcpSchema` response/permission types (`RequestPermissionRequest`, `PermissionOption`, `LoadSessionResponse`, `NewSessionResponse`, `ResumeSessionResponse`) are not ported to Rust; only ACP error types/emission helpers exist elsewhere.
6. `makeGrokAcpRuntime` needs `ChildProcessSpawner`, `SecureRandom`, `Scope`, `HostProcess.Platform` and `AcpSessionRuntime.layer` service construction; Rust needs an explicit runtime trait/struct decision for `applyGrokAcpModelSelection` and for `makeGrokAcpRuntime` (the TS test's recording runtime only implements `setSessionModel`).

Per port rules, missing generated contract types are listed under QUESTIONS instead of copied, and functions calling unported modules are left NOT DONE rather than stubbed. Existing combined blocker analysis: PR #3409 (`docs/rust-ports/2090-2099-cursor-grok-analysis.md`).

## Checklist (declarations in scope)

- [ ] `GROK_API_KEY_ENV` (`"XAI_API_KEY"`) — NOT DONE (held with blocked module group; no partial file added).
- [ ] `GROK_OAUTH2_REFERRER_ENV` (`"GROK_OAUTH2_REFERRER"`) — NOT DONE (same).
- [ ] `T3_CODE_OAUTH_REFERRER` (`"t3code"`) — NOT DONE (same).
- [ ] `GROK_AUTH_METHOD_API_KEY` (`"xai.api_key"`) — NOT DONE (same).
- [ ] `GROK_AUTH_METHOD_CACHED_TOKEN` (`"cached_token"`) — NOT DONE (same).
- [ ] `GROK_DRIVER_KIND` — NOT DONE: `ProviderDriverKind` generated type missing.
- [ ] `GrokAcpRuntimeGrokSettings` — NOT DONE: `GrokSettings` unported.
- [ ] `GrokAcpRuntimeInput` — NOT DONE: depends on `AcpSessionRuntimeOptions`, `RuntimeMode`, `GrokSettings`.
- [ ] `GROK_SUPPORTED_RUNTIME_MODES` (`["approval-required","auto","full-access"]`) — NOT DONE (blocked module group).
- [ ] `grokAcpSpawnArgs` — NOT DONE: needs `RuntimeMode` contract type; pure argv branches documented below.
- [ ] `buildGrokAcpSpawnInput` — NOT DONE: depends on `AcpSpawnInput` and `RuntimeMode`.
- [ ] `resolveGrokAuthMethodId` — NOT DONE (blocked module group; pure logic uses `XAI_API_KEY` trim).
- [ ] `grokAcpRuntimeProcessOwnership` — NOT DONE: depends on `AcpSessionRuntimeOptions` fields (`ownDescendantProcessGroups` = linux, `ownDetachedProcessGroup` = true, `processGroupPlatform`).
- [ ] `GROK_ACP_CANCEL_META` (`{cancelTrigger:"ctrl_c"}`) — NOT DONE (blocked module group).
- [ ] `GROK_ACP_INITIALIZE_META` (`{clientType:"extension"}`) — NOT DONE (blocked module group).
- [ ] `GROK_ALLOW_EDITS_SESSION_OPTION_ID` (`"allow-edits-session"`) — NOT DONE (blocked module group).
- [ ] `grokApprovalOptions` — NOT DONE: needs ACP `RequestPermissionRequest`/`PermissionOption` and generated `ProviderApprovalOption`; decision labels `Cancel`, `Decline`, `Allow all edits this session`, `Approve`.
- [ ] `makeGrokAcpRuntime` — NOT DONE: needs `AcpSessionRuntime.layer`, `makeXAiPromptCompletionRuntime`, `HostProcess.Platform`, `ChildProcessSpawner`, `SecureRandom`, `Scope`.
- [ ] `GROK_DEFAULT_MODEL_SLUG` (`"grok-build"`) — NOT DONE (blocked module group).
- [ ] `resolveGrokAcpBaseModelId` — NOT DONE: needs `normalizeModelSlug` and `GROK_DRIVER_KIND`.
- [ ] `GROK_REASONING_EFFORT_TOKEN` (`/^[a-z0-9][a-z0-9._-]{0,31}$/i`) — NOT DONE (blocked module group).
- [ ] `isValidGrokReasoningEffortToken` — NOT DONE: regex helper; pure once module is unblocked.
- [ ] `normalizeGrokReasoningEffort` — NOT DONE: trim + token validation; pure once module is unblocked.
- [ ] `currentGrokModelIdFromSessionSetup` — NOT DONE: needs ACP session setup response types.
- [ ] `currentGrokReasoningEffortFromSessionSetup` — NOT DONE: needs ACP `models.currentModelId` / `availableModels[]._meta.reasoningEffort` types.
- [ ] `applyGrokAcpModelSelection` — NOT DONE: needs an `AcpSessionRuntime`/`setSessionModel` trait shape and ACP error type mapping.

## Behavior notes / test cases to port (8)

1. `grokAcpSpawnArgs(undefined)` => `["agent","stdio"]`.
2. `grokAcpSpawnArgs("approval-required")` => `["--permission-mode","default","agent","stdio"]`; `"auto"` => `["--permission-mode","auto","agent","stdio"]`; `"full-access"` => `["agent","--always-approve","stdio"]`.
3. Model differs: `currentModelId:"grok-build"`, `requestedModelId:"grok-mock-alt"` => one `setSessionModel("grok-mock-alt")` call with no meta, result `"grok-mock-alt"`.
4. Reasoning effort only: `currentModelId:"grok-4.6"`, current high, requested xhigh => `setSessionModel("grok-4.6", {reasoningEffort:"xhigh"})`, result `"grok-4.6"`.
5. Malformed effort `"not a token"` with changed model/effort => call without `reasoningEffort` meta.
6. Requested matches current `"grok-build"` => no call, result `"grok-build"`.
7. Product slug requested with current `"grok-4.6"` => no call, result `"grok-4.6"`.
8. Product slug requested + reasoning xhigh on current `"grok-4.6"` => `setSessionModel("grok-4.6", {reasoningEffort:"xhigh"})`, result `"grok-4.6"`.
   Also `applyGrokAcpModelSelection` edge cases from code: `targetModelId === undefined` => no call, return current; `mapError` maps ACP failure; error propagation.

## Unblock requirements / questions

1. Port `provider-acp/src/server/AcpSessionRuntime.ts` (or expose the minimal `AcpSessionRuntimeOptions`, `AcpSpawnInput`, `setSessionModel`, layer/runtime traits needed here).
2. Port `provider-grok/src/server/xaiAcpExtension.ts` `makeXAiPromptCompletionRuntime` and `provider-grok/src/settings.ts` `GrokSettings`.
3. Port `normalizeModelSlug` from `packages/shared/src/model.ts` (provider_options.rs).
4. Generate `ProviderApprovalOption`, `ProviderDriverKind`, `RuntimeMode` from contracts into `ortres-types`; port ACP permission/session setup schema types or define the approved slim shapes.
5. Decide the Rust trait/struct for `AcpSessionRuntime` and `setSessionModel` used by `applyGrokAcpModelSelection`, then port all 8 TS cases unchanged.

## Verification

Docs-only; no Rust files changed. `git diff --stat origin/main` contains only this analysis file.
