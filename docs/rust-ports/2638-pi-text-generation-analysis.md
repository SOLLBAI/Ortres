# X784 `packages/provider-pi/src/server/textGeneration.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2638. Target: `rust/crates/ortres-provider/src/provider_pi/server_text_generation.rs`.

**Result: BLOCKED by open `Depends on` issues and unported Pi RPC/operations modules.** This branch is docs-only (`feat/2638-pi-text-generation`); no Rust code is drafted. Selected as a free (unclaimed/uncommented) issue after the manager-suggested #2311/#2321/#2480/#2481/#2665 were already taken by other worktrees/PRs.

## Dependency status

| Dependency | State | Notes |
| --- | --- | --- |
| #2344 X644 `provider-core/server/textGenerationOperations.ts` | **Open / Backlog** (unclaimed) | Needed for `TextGenerationOperations.decodeJsonReply`, `withoutInvestigation`, `fromRunner`; absent. |
| #2518 X775 `provider-pi/server/gateway.ts` | **Open / Backlog** | Needed for `PiGatewaySource`, `unmanagedPiGatewaySource`, `forBackground`; absent (`provider_pi` has only `server_flavor`, `settings`, `mod`, un-wired files). |
| #2351 X779 `provider-pi/server/mcpInjection.ts` 1–323 | **Open / Backlog** | Needed for `resolvePiLaunchArgs`, `buildPiRpcLaunch`; absent. |
| #2438 X780 `mcpInjection.ts` 324–443 | **Open / Backlog** | Included in `buildPiRpcLaunch`; absent. |
| #1935 X781 `modelCapabilities.ts` | Closed Done, PR #3260 merged | `rust/crates/ortres-provider/src/provider_pi/server_model_capabilities.rs` exists; `isPiThinkingLevel`. Note `provider_pi/mod.rs` currently only declares `server_flavor` and `settings` — files exist un-wired. |
| #2578 X782 `status.ts` 1–348 | **Open / Backlog** (hard) | Needed for `runPiVersionCommand` dependencies; absent. |
| #2611 X783 `status.ts` 349–766 | **Open / Backlog** (hard) | Needed for `runPiVersionCommand`; absent. |
| #2083 X1070 provider-core small files | Closed Done, PR #3202 merged | `compatibility.ts` helpers (`ProviderCompatibilityLookup`, `noCompatibilityPolicy`, `brokenVersionDetail`) ported under `provider_core`; `snapshotProbe.parseGenericCliVersion` (#1211/#1097 listed available) must be verified. |
| #1933 X1084 `flavor.ts` | Closed Done, PR #3167 merged | `rust/crates/ortres-provider/src/provider_pi/server_flavor.rs`; `PI_FLAVOR`. |

Because #2344, #2518, #2351, #2438, #2578, #2611 are not merged, issue rule 1 requires `BLOCKED` (stop before coding).

## Additional missing inputs beyond Depends on

- **Pi RPC unported:** `makePiRpcConnection`, `piRecordField`, `piRecordString`, `resolvePiModelSlug` from `./rpc.ts` (#1099 listed available) are not present in `provider_pi` (only `mod.rs`, `server_commands.rs`, `server_flavor.rs`, `server_gateway_extension_source.rs`, `server_model_capabilities.rs`, `settings.rs`; no `rpc.rs`). `connection.request` / `connection.events` Queue semantics and `PiRpcError` shape (`_tag`, `operation`, `detail`) needed.
- **Provider contracts missing in generated Rust:** `ProviderDriverKind` (used for `compatibility(flavor.driverKind, version)` and `PI_FLAVOR.driverKind`) was not found in `ortres-types` (search finds only `TextGenerationError` inside `vcs.rs` unions at :2071/:2454, likely generated as union variant not standalone error struct). `getModelSelectionStringOptionValue` from `shared/model.ts` is claimed present in `provider_options.rs` (verify function name/port); `TextGenerationError` construction fields `operation`, `detail`, optional `cause` need generated struct/Schema mapping.
- **ChildProcessSpawner / Effect runtime:** `makePiTextGeneration` yields `ChildProcessSpawner`, runs `connection.request` with `Effect.orElseSucceed`, `Effect.timeoutOption(PI_TIMEOUT_MS)`, `Effect.scoped`, `Effect.ignoreCause({log:true})`, `Queue.take` event loop, timeout 4s version probe; maps errors with `Effect.mapError`; tests use `it.effect` and fake RPC/child spawner. Rust needs spawner/queue/scope/timeout seam (`ortres-provider` lacks ChildProcessSpawner; only `server_collect_stream_text` / tokio process available) and a test harness for fake Pi rpc events.

## Declarations in scope checklist

- `PI_TIMEOUT_MS = 180_000`.
- `isTextGenerationError`: `Schema.is(TextGenerationError)` — runtime structural check against generated `TextGenerationError` (`_tag === "TextGenerationError"`? verify generated union tag in `ortres-types/src/vcs.rs` around :2071; no local copy). No public Rust name needed? TS const private; port as private helper over error type.
- `piTurnErrorDetail(error_message: Option<&str>) -> String`:
  - regex `/^([45]\d\d)\b/` (JavaScript `\d` is ASCII `[0-9]`; use `^([45][0-9]{2})\b` in Rust regex; `\b` on digits);
  - `None`/no match -> `"Pi could not generate text: the model provider reported an error."`;
  - match -> `"Pi could not generate text: the model provider returned HTTP {status}."`.
- `makePiTextGeneration(piSettings, environment = process.env, gatewaySource = unmanagedPiGatewaySource, compatibility = noCompatibilityPolicy, flavor = PI_FLAVOR)`:
  - obtains spawner;
  - `runPiJson(request)` runner:
    - `thinking = getModelSelectionStringOptionValue(modelSelection, "thinking")`;
    - if thinking defined and `isPiThinkingLevel(thinking)`: call `runPiVersionCommand(piSettings, environment, cwd, flavor)` with **4_000ms timeout** + provided spawner; `output` Some and code==0 -> `parseGenericCliVersion("${stdout}\n${stderr}")` else `None`; `broken = version===null ? "Ortres could not determine the ${flavor.displayName} version. Update ${flavor.displayName} and try again." : brokenVersionDetail({name: flavor.displayName, version, advisory: compatibility(flavor.driverKind, version)})`; if `broken` Some -> fail `TextGenerationError {operation, detail: broken}`;
    - `resolvePiLaunchArgs(piSettings.launchArgs)`; `!resolvedLaunchArgs.ok` -> fail `TextGenerationError {operation, detail: resolvedLaunchArgs.message}`;
    - `gateway = gatewaySource.forBackground`; `buildPiRpcLaunch({launchArgs: resolvedLaunchArgs.args, environment, mcpSession: undefined, extensionPath: undefined, gateway, gatewayExtensionPath: gateway?.extensionPath, ephemeral: true, shortLived: true, disableExtensions: true, disableTools: true})`; comment: background naming/content helpers must never mutate workspace;
    - `makePiRpcConnection({command: piSettings.binaryPath || flavor.binaryName, args: launch.args, cwd, env: launch.env})` with provided spawner;
    - if `modelSelection.model !== "default"`: request `{type:"get_available_models"}` catching error -> undefined; `resolvePiModelSlug(modelSelection.model, piRecordField(inventory, "models"))`; `None` -> fail `TextGenerationError {operation, detail: "Pi model '${modelSelection.model}' must use provider/model format."}`; request `{type:"set_model", provider: parsed.provider, modelId: parsed.modelId}` mapping `PiRpcError` where `operation === "set_model"` -> `TextGenerationError { operation, detail: "Pi rejected model '${modelSelection.model}': ${error.detail ?? "unknown error"}. If the model comes from a Pi extension or package, text generation cannot use it because it runs Pi with --no-extensions. Pick a built-in Pi model or one defined in Pi's models.json.", cause: error }` else error;
    - if thinking defined and `isPiThinkingLevel(thinking)`: request `{type:"set_thinking_level", level: thinking}` ignored with log;
    - request `{type:"prompt", message: prompt}`;
    - event loop `while(true)` taking `connection.events`: `type === "agent_settled"` return; `type === "message_end"` and `piRecordString(message,"role") === "assistant"` -> `turnError = piRecordString(message,"stopReason") === "error" ? piTurnErrorDetail(piRecordString(message,"errorMessage")) : undefined` (latest wins);
    - `data = request({type:"get_last_assistant_text"})`; `text = object non-null && typeof text === "string" ? text.trim() : ""`; if empty -> fail `TextGenerationError { operation, detail: turnError ?? "Pi returned empty output." }`;
    - return `TextGenerationOperations.decodeJsonReply(request, "Pi", text)`.
  - error/timeout wrapper: `Effect.timeoutOption(PI_TIMEOUT_MS)`; timeout -> fail `TextGenerationError { operation, detail: "Pi request timed out." }`; map error: if `isTextGenerationError` keep, else wrap `{ operation, detail: "Pi text generation failed.", cause }`; scoped;
  - returns `TextGenerationOperations.fromRunner("PiTextGeneration", TextGenerationOperations.withoutInvestigation("Pi", runPiJson))`.
- Export only `PI_TIMEOUT_MS`, `isTextGenerationError` (TS private), `piTurnErrorDetail` (TS private), `makePiTextGeneration` — exact Rust names snake_case; no new public types.

## Tests (required)

`packages/provider-pi/src/server/textGeneration.test.ts` has **10 `it.effect` cases**:
1. sets requested thinking level before prompting (:83)
2. runs Pi offline since process stopped as soon as it answers (:110)
3. borrows a background gateway credential for the run and loads only its extension (:139)
4. names the model and disabled extensions when Pi cannot load it (:196)
5. selects provider and id Pi reported when provider contains a slash (:222)
6. reports Pi's turn error when reply is empty (:277)
7. keeps Pi's raw error text out of the error (:286)
8. keeps reply when Pi answers after a failed attempt (:297)
9. drops an earlier error once a later attempt succeeds (:308)
10. generates at Pi's default level when Pi rejects the saved thinking level (:390)

All use fake/scripted Pi RPC child process, effect layers/scope/timeout, contracts `TextGenerationError`, gateway/credential mocks; TS cases: 10, Rust cases ported: 0 (NOT DONE until dependencies/runtime exist).

## Blockers / questions

1. Wait for open deps (#2344, #2518, #2351, #2438, #2578, #2611) to merge and for `rpc.ts` (#1099), `snapshotProbe.ts` (#1211/#1097), `textGenerationOperations`, `gateway`, `mcpInjection`, `status.runPiVersionCommand` to be available in Rust.
2. Generate/find `ProviderDriverKind` and verify `TextGenerationError` shape + `getModelSelectionStringOptionValue` in Rust `provider_options`; confirm `PI_FLAVOR.driverKind` provider kind string.
3. Define Rust child-process/RPC connection/queue/scope/timeout seam (ChildProcessSpawner absent in `ortres-provider`; fake RPC event queue for tests) and explicit parameter mapping for Effect services (`piSettings, environment, gatewaySource, compatibility, flavor`).
4. Branch `feat/2638-pi-text-generation`; docs-only, no Rust code written.

— Ortres
