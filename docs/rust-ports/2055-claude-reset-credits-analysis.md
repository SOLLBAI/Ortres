# #2055 X422 claudeResetCredits analysis

Issue: [#2055](https://github.com/SOLLBAI/Ortres/issues/2055) — port
`apps/server/src/provider/claudeResetCredits.ts` (320 lines) to Rust.

## Dependency

- #1944 (X794 `packages/shared/src/HostProcess.ts`): **merged** (PR #3164).
  `ortres_shared::host_process::{platform, home_directory}` is available.
- No other dependency in the issue; target file lives in `ortresd` (there is no
  `ortres-provider-claude` crate in the workspace, matching the issue's `Files` section).

## Branch

`feat/2055-claude-reset-credits`, based on `origin/main` `60bb93274`.

## Files

- `rust/crates/ortresd/src/provider/claude_reset_credits.rs` (new port and tests)
- `rust/crates/ortresd/src/main.rs` (module line inside `mod provider`)

## Checklist — declarations in scope

- [x] `API_BASE` (`https://api.anthropic.com`)
- [x] `PROGRAM` (`cedar_ember`)
- [x] `GRANT_ID`, `REQUEST_ID`, `COMPLETE_TIMESTAMP` regex constants
- [x] `Credentials` (camelCase decode of `claudeAiOauth.accessToken`)
- [x] `Config` (camelCase decode of `oauthAccount.organizationUuid/accountUuid`)
- [x] `Grant` + `decodeGrant` (regex id, non-negative integer `resets_left`, optional fields)
- [x] `CedarEmber` + `decodeCedarEmber`
- [x] `UsageResponse`
- [x] `ClaimResponse` (snake_case result literal)
- [x] `RESET_CREDIT_FAILURES` (all 8 keys/messages byte-for-byte)
- [x] `ClaudeResetCreditError`
- [x] `isClaudeResetCreditError`
- [x] `isSettledClaudeResetCreditFailure`
- [x] `isFutureTimestamp` (UTC pattern, calendar-day validation, future check)
- [x] `RESET_KINDS`, `ResetKind`, `grantKind`
- [x] `claudeResetCreditsToContract` (live filtering, next grant, options by kind in
      session/weekly/fable/full order, expiration formatting)
- [x] `readJson` (NotFound reads `{}`)
- [x] `readAccessToken` (darwin returns none, trims token, empty is none)
- [x] `withClaudeHeaders`
- [x] `readClaudeResetCredits` (GET `/api/oauth/usage?cedar_ember=1&skip_spend=1`,
      10s timeout, failures and 429 return none) with private platform/HTTP seam for tests
- [x] `readClaudeOauthAccount`, `readClaudeOrganizationId`, `claudeAccountConfigPath`
- [x] `consumeClaudeResetCredit` (id validation, signed-out check, POST
      `/api/organizations/{org}/reset_rate_limits`, 25s timeouts, 429/401/403 mapping,
      claim result mapping, malformed/unsettled failures) with private platform/HTTP seam
- [x] Extra internal port helper: `OauthAccount` mirrors the inline `Config["oauthAccount"]`
      type because `readClaudeOauthAccount` returns it from a public function.

NOT DONE: none.

## Tests

`apps/server/src/provider/claudeResetCredits.test.ts` has 8 cases and all 8 are ported:

1. counts live grants and pins the next usable one
2. offers each kind of reset by its own grant
3. offers nothing to redeem without a usable next grant or an eligible account
4. reads the grants with the CLI's request
5. reads nothing from keychain logins or failed requests
6. claims the grant for the organization
7. maps each answer to an outcome or a failure
8. refuses malformed ids without sending anything

TS cases: 8, Rust cases: 8.

The TS test could not be run locally before porting because this worktree has no
`node_modules` (`vite-plus` missing); expected values come from the TS test and contracts.
Tests use an injected `ClaudeHttpClient` so no network is touched.

## Verify

```text
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd
```

All pass.
