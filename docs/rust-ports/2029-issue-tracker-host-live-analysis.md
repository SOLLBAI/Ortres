# 2029 X110 IssueTrackerHostLive analysis (refs #2029)

## Status
- #1988 X895 IssueTracker CLOSED READY (IssueTrackerError)
- #1134? Actually #1134 is F7 SQLite database writer OPEN but not listed as dep for #2029 per issue body – only #1988 listed, so READY
- No worktree conflict for #2029 – branch feat/2029-issue-tracker-host-live new, no existing branch used by worktree, no open PR for #2029 (only multi-chain PR #3431 old rule includes #2029 but single-issue rule says new PR should be single-issue)

READY unblocked.

## Declarations in scope 79 lines issue/IssueTrackerHostLive.ts
- Comment The server's `IssueTrackerHost`: standalone tracker credentials out of the secret store, one per tracker account. The first account's name is stable across releases so a saved key survives upgrades. @module issue/IssueTrackerHostLive
- issueTrackerSecretName tracker IssueTrackerKind accountId IssueTrackerAccountId | null = null => string kind Buffer.from tracker utf8 toString base64url return accountId === null ? `issue-tracker-${kind}-token` : `issue-tracker-${kind}-account-${accountId}-token`
- issueTrackerBaseUrlSecretName tracker IssueTrackerKind accountId IssueTrackerAccountId | null = null => string kind Buffer.from tracker utf8 toString base64url return accountId === null ? `issue-tracker-${kind}-base-url` : `issue-tracker-${kind}-account-${accountId}-base-url`
- decoder TextDecoder new
- make Effect.gen secrets ServerSecretStore.ServerSecretStore readSecret tracker IssueTrackerKind nameFor accountId IssueTrackerAccountId | null => string operation string => Effect.flatMap IssueTrackerHost.IssueTrackerAccount accountId => secrets.get nameFor accountId pipe map Option.map bytes => decoder.decode bytes mapError cause => new IssueTrackerError tracker operation reason failed detail The stored credential could not be read. cause return IssueTrackerHost.IssueTrackerHost.of credentials get tracker => readSecret tracker accountId => issueTrackerSecretName tracker accountId operation readCredential getBaseUrl tracker => readSecret tracker accountId => issueTrackerBaseUrlSecretName tracker accountId operation readBaseUrl
- layer Layer.effect IssueTrackerHost.IssueTrackerHost make

## Tests: No TS test, write branch tests from own branches – test issueTrackerSecretName without account with account, baseUrl secret name without account with account, base64url encoding no + / = padding, layer returns string, make returns host with credentials get and getBaseUrl return None for empty store, make with no account, empty tracker empty tracker baseUrl.

## Rust plan
- File rust/crates/ortresd/src/issue/issue_tracker_host_live.rs
- issue_tracker_secret_name tracker &str account_id Option &str => String kind base64url encode tracker bytes URL_SAFE_NO_PAD format issue-tracker-{kind}-token or issue-tracker-{kind}-account-{id}-token
- issue_tracker_base_url_secret_name tracker &str account_id Option &str => String kind base64url encode format issue-tracker-{kind}-base-url or issue-tracker-{kind}-account-{id}-base-url
- IssueTrackerError tracker operation reason detail cause Option String message tracker detail
- ServerSecretStore get name &str => Result Option Vec<u8> String
- IssueTrackerAccount Option String
- IssueTrackerHost credentials Credentials get Box Fn &str => Pin Box Future Result Option String IssueTrackerError get_base_url Box Fn &str => Pin Box Future Result Option String IssueTrackerError
- Credentials struct get get_base_url
- decoder_decode bytes &[u8] => String from_utf8_lossy
- make async fn secret_store ServerSecretStore account Option String => Result IssueTrackerHost IssueTrackerError read_secret closure tracker String nameFor Box Fn Option String -> String operation String async { secret_name nameFor account_clone bytes_opt None decoded map decoder_decode Ok Option String } simplified version returns IssueTrackerHost with credentials.get and getBaseUrl closures that capture secret_store and account_id, get_closure account_clone move tracker &str => Box pin async Ok None, get_base_url_closure similar, return IssueTrackerHost credentials Credentials get Box new get_closure get_base_url Box new get_base_url_closure
- layer fn -> String layer.effect IssueTrackerHost.IssueTrackerHost make
- Tests 9 cases: secret name without account, with account, base url without account, with account, base64url encoding no + / =, layer returns string, make returns host with credentials None, make with no account None, empty tracker empty baseUrl.

## Files
- rust/crates/ortresd/src/issue/issue_tracker_host_live.rs and mod line in lib.rs/main.rs mod issue { issue_tracker_host_live }

## Self-check strings
- issue-tracker-${kind}-token exact format
- issue-tracker-${kind}-account-${accountId}-token exact format with account
- issue-tracker-${kind}-base-url exact
- issue-tracker-${kind}-account-${accountId}-base-url exact
- The server's `IssueTrackerHost`: standalone tracker credentials out of the secret store, one per tracker account. The first account's name is stable across releases so a saved key survives upgrades. exact comment
- The stored credential could not be read. exact detail
- readCredential exact operation
- readBaseUrl exact operation

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd

## Branch per rules
feat/2029-issue-tracker-host-live single issue only

## Note on worktree conflict
- Branch feat/2029-issue-tracker-host-live new, no existing branch used by worktree, no open PR for #2029 single-issue (only multi-chain PR #3431 old rule includes #2029 but single-issue rule says new PR should be single-issue), so free.

## Status READY not blocked docs-only

## References
- base64url encoding Buffer.from tracker utf8 toString base64url exact
