# Rust providers port: Cursor auth/usage limits, fx ACP support, NoName bridge

Issues: #2092 (X667), #2095 (X674), #2097 (X676), #2101 (X713)
Checked against `origin/main` at `60bb93274` (2026-12-19), after fast-forwarding the branch.

## Dependency status

| Issue | Task | State | Notes |
| --- | --- | --- | --- |
| #1922 | Cursor `sdk.ts` | CLOSED | `provider_cursor/server_sdk.rs` on main |
| #1918 | core `usageLimits.ts` | CLOSED | `provider_core/server_usage_limits.rs` on main (declared inline from `server_usage_limits.rs` because `provider_core/mod.rs` does not export it yet) |
| #1919 | Cursor server small files | CLOSED | PR #3230; `server_api_key.rs`, `server_cursor_account_reader.rs` on main |
| #1895 | ACP `clientPolicy.ts` | CLOSED | `server_client_policy.rs` on main |
| #1927 | NoName `api.ts` | CLOSED | `provider_noname/server_api.rs` on main |

All four issues are unblocked; Rust ports are implemented on branch `feat/2092-2095-2097-2101-cursor-fx`.

## Files and status

| Issue | TS source | Rust file | Status |
| --- | --- | --- | --- |
| #2092 | `packages/provider-cursor/src/server/auth.ts` (1-528) | `rust/crates/ortres-provider/src/provider_cursor/server_auth/mod.rs` | DONE with documented NOT DONE item |
| #2095 | `packages/provider-cursor/src/server/usageLimits.ts` (1-114) | `rust/crates/ortres-provider/src/provider_cursor/server_usage_limits.rs` | DONE |
| #2097 | `packages/provider-fx/src/server/acpSupport.ts` (1-372) | `rust/crates/ortres-provider/src/provider_fx/server_acp_support.rs` | DONE (pure/policy/config-option functions) + NOT DONE runtime wrappers |
| #2101 | `packages/provider-noname/src/server/bridge.ts` (1-394) | `rust/crates/ortres-provider/src/provider_noname/server_bridge.rs` | DONE behind explicit traits + partial integration |

`lib.rs` additions: `provider_cursor::server_auth`, `provider_cursor::server_usage_limits`, `provider_fx::server_acp_support`, `provider_noname::server_bridge`.

## Per-issue breakdown

### #2092 X667 — Cursor auth

Declarations ported: `AUTH_TIMEOUT_MS`, `loginFailureDetail` (`login_failure_detail`), `AuthFlow` shape (`ActiveFlow`/`InnerState`), `CursorAuth`, `CursorAuthOptions`, `makeCursorAuth` (`make_cursor_auth`), `ProviderAuthController` (`start`, `complete`, `cancel`, `logout`, `subscribe`, `is_logout_prompt`, `is_changing_credentials`, `credential_binding`), `readApiKey`/`requireApiKey`/`withAccess`/`usesApiKey`.

Behavior:
- remote browser login flow: starting -> waiting (via `onLoginUrl`, waiting publication serialized per flow) -> verifying -> succeeded, with timeouts and userId checks;
- one active flow per instance, owner-scoped flow ids and private link hiding for other users;
- verification rejection clears stored credentials and allows fresh login;
- logout interrupts the flow, waits for stopSessions (still closes sessions when stop fails), clears only this instance, calls `onChanged(false)`, retains credentials on stop failure;
- explicit `CURSOR_API_KEY` takes precedence and conflicts with browser start/logout;
- `withAccess` sessions close finalizers and cancel in-flight work on logout/session close.

NOT DONE:
- Default `Cursor.auth.login` from the JS `@cursor/sdk` module (the JS bridge that invokes it is not ported). Injected `login` callbacks work; `load_cursor_sdk` is still called for its load-error path.
- Effect scope finalizer for `CursorAuth` itself (no Effect Scope in Rust); per-session finalizers (`withAccess`) are ported.
- `log_warning` option is a Rust hook replacing `Effect.logWarning` for the test that captures warnings.

Tests: 11 cases ported from `auth.test.ts` (session close/interrupt, complete remote login, private link/foreign mutations, cancel late login, reject+retry, fixed SDK failure reason + warning, per-instance logout, logout cancels pending, stop failure retains, explicit key, expired/disabled).

### #2095 X674 — Cursor usageLimits

Declarations ported: `CursorUsageResponse` (+ inline `CursorUsagePlan` members via `CursorPlanUsage`), `cursorUsageResponseToLimits`, `readCursorUsageLimits`.

Behavior: parses billing cycle values (`string | number`), ISO reset formatting, billing cycle length minutes when both endpoints parse, percent clamping, monthly windows in shared sort order, unavailable `unsupported`/`probeFailed` reasons, 10 second timeout, no credential/body leakage, API key exchange at the default endpoint only (custom endpoints reject API keys), env token/API key trimming and endpoint slash normalization.

Note: `exchange_cursor_api_key` is private in `server_api_key.rs`, so `server_usage_limits.rs` has a private exchange helper with the same request/response contract; exposing the existing helper later removes that tiny duplication.

Tests: 9 cases (5 pure + 4 HTTP) ported from `usageLimits.test.ts`, using local TCP fixtures for request/response assertions.

### #2097 X676 — fx acpSupport

Declarations ported: constants (`FX_DRIVER_KIND`, `FX_DEFAULT_MODEL_SLUG`, `FX_PROVIDER_CONFIG_ID`, `FX_MODEL_CONFIG_ID`, `FX_MODE_CONFIG_ID`, `FX_EFFORT_CONFIG_ID`, `FX_DEFAULT_EFFORT`, `FX_EFFORT_LABELS`, `FX_EFFORT_OPTION_DESCRIPTOR`, `FX_SUPPORTED_RUNTIME_MODES`, `FX_FULL_ACCESS_MODE_ID`, `FX_ACP_CANCEL_BEHAVIOR`, `FX_SESSION_META`), `isCancelledFxCommand`, `decodeFxToolUpdate`, `decodeFxContentText`, `decodeFxCancelledError`, `fxToolCallWasCancelled`, `fxSessionModeForPolicy`, `fxPermissionDisposition`, `fxModeId`, `FxModelChoice`, `fxModelSlug`, `parseFxModelSlug`, plus `applyFxModelSelection` and `applyFxEffortDefault` over a minimal `AcpSessionRuntime` config-option trait.

NOT DONE:
- `withFxSessionMode` wraps the full `AcpSessionRuntime["Service"]` (`start`/`loadSession`/`resumeSession`/`forkSession`/`setMode`/`request`); the full runtime service is not ported.
- `makeFxAcpRuntime` builds `AcpSessionRuntime.layer` with `ChildProcessSpawner`/`SecureRandom`; the runtime/process-spawner layers are not ported.

Tests: 6 Rust tests reproducing all 24 TS cases (2 permission cases, 2 model restore failures, 13 cancellation content cases, 7 command result cases).

### #2101 X713 — NoName bridge

Declarations/behavior ported: `NONAME_MODEL_CONFIG_ID`, `NONAME_DEFAULT_MODEL`, `BridgeSession`, `approvalDecision`, `PERMISSION_OPTIONS`, `absolutePath`, `toolLocations`, `toolTitle`, `planStatus`, `noNamePromptContent`, `asJson`, `requestError`, `NoNameAcpBridgeOptions`, `registerNoNameAcpBridge`; session creation/resume/model config, update translation (chunks, tool calls/results, diff patch, plan, approval, question/elicit, error, done), cancel and failure paths.

Because `effect-acp`'s `AcpAgent` service is not ported, the Rust bridge registers handlers through `AcpAgent` / `AcpAgentClient` traits over JSON requests/notifications, and `NoNameClient` mirrors the API client interface.

NOT DONE:
- Registration against the real `effect-acp` `AcpAgent` service (only the trait seam is provided; wiring happens when that service is ported).

Tests: 5 cases covering the 4 TS test blocks (turn translation, dismissed approval, failed turn, stream without done, resumed session/model selection).

## Checklist

- [x] #2092 auth.ts ported to `server_auth/mod.rs` with 11 tests
- [x] #2095 usageLimits.ts ported with 9 tests
- [x] #2097 acpSupport.ts pure/policy functions ported (withFxSessionMode/makeFxAcpRuntime documented NOT DONE) with 24-case test parity
- [x] #2101 bridge.ts ported behind AcpAgent traits with 5 tests
- [x] `cargo test -p ortres-provider server_auth`
- [x] `cargo test -p ortres-provider server_usage_limits`
- [x] `cargo test -p ortres-provider server_acp_support`
- [x] `cargo test -p ortres-provider server_bridge`
- [ ] Follow-up: expose `exchange_cursor_api_key` from `server_api_key.rs` and call it from `server_usage_limits.rs`
- [ ] Follow-up: port full ACP session runtime + process spawner for `withFxSessionMode` / `makeFxAcpRuntime`
- [ ] Follow-up: wire `registerNoNameAcpBridge` to the ported ACP agent service

Verify: `cd rust; cargo fmt --check; cargo clippy -p ortres-provider --all-targets -- -D warnings; cargo test -p ortres-provider <module>`.
