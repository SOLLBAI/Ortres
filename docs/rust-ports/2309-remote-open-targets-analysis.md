# #2309 X85 RemoteOpenTargets — dependency analysis (BLOCKED, docs only)

Source: `apps/server/src/environment/RemoteOpenTargets.ts` (102 lines).
Target: `rust/crates/ortresd/src/environment/remote_open_targets.rs`.

## Dependency check

Closed and present on `origin/main` `60bb93274`:
- #1781 (X89 `staleWhileRevalidate.ts`) CLOSED: `rust/crates/ortresd/src/environment/stale_while_revalidate.rs` exists (`REFERENCE... make` reusable helper). ✅
- #1944 (X794 `HostProcess.ts`) CLOSED: `ortres_shared::host_process::{platform, hostname, username}` exist. ✅
- #1947 (X797 `Net.ts`) CLOSED: `rust/crates/ortres-shared/src/net.rs` exists with `has_listener_on_host` (and related listeners functions). ✅

Open blocker:
- #2300 (X1105 `packages/tailscale/src/index.ts`) is still **OPEN**. Imports `readTailscaleStatus` and `readTailscaleSshEnabled` have no Rust port (`rg read_tailscale_status|read_tailscale_ssh_enabled` = 0 under `rust/`). Per issue step 1, stop and report BLOCKED; no Rust file added.

Other imported pieces:
- `ChildProcessSpawner` equivalent is available through `ortresd::process_runner` (ProcessRunner::run with ProcessRunInput timeout/command/args), but tailscale readers are the missing dependency.
- `RemoteOpenTarget` contract type from `@ortres/contracts` — verify generated `ortres-types` availability when the port starts.

## Breakdown / checklist for lines 1–102

Constants:
- `SSH_PORT = 22`
- `TARGETS_CACHE_TTL = "60 seconds"`

Types/service:
- `RemoteOpenTargets { resolveTargets: () -> ReadonlyArray<RemoteOpenTarget> }`
  (`Context.Service` -> explicit struct with `resolve_targets()` returning
  `Result<Vec<RemoteOpenTarget>, Error>` or async fn).
- Need `RemoteOpenTarget` serde shape: `{ kind: "tailscale" | "mdns", host: String,
  username?: String (omitted when username is null) }`.
- `make` dependencies passed explicitly: process runner/spawner, NetService equivalent
  (`has_listener_on_host(port, host)`), tailscale readers, hostname, username.

Discovery logic (`discoverTargets`):
1. Check both loopback families concurrently:
   `net.has_listener_on_host(22, "127.0.0.1") || net.has_listener_on_host(22, "::1")`.
   (comment: sshd can bind IPv6-only)
2. `username = HostProcess.Username` (nullable).
3. `tailscaleStatus = readTailscaleStatus` with `orElseSucceed(null)` (any failure -> null).
4. `magicDnsName = tailscaleStatus.running === false ? null : (tailscaleStatus.magicDnsName ?? null)`.
5. If `!sshdListening`:
   - if `magicDnsName === null` return `[]` early.
   - `tailnetSshdListening = any(has_listener_on_host(22, address) for address in
     tailscaleStatus.tailnetIpv4Addresses ?? [])`.
   - `sshRoute = tailnetSshdListening || readTailscaleSshEnabled.orElseSucceed(false)`.
   - if sshRoute push `{ kind: "tailscale", host: magicDnsName, username? }`;
   - return targets.
6. If sshd listening:
   - if magicDnsName non-null push same tailscale target.
   - `hostname = HostProcess.Hostname`; `shortHostname = hostname.split(".")[0].trim()`
     (comment: FQDN mDNS uses first label); if non-empty push
     `{ kind: "mdns", host: "${shortHostname}.local", username? }`.
   - return targets.
- Username null/undefined must not add a `username` key; Rust model should use
  `Option<String>` + `skip_serializing_if = "Option::is_none"`.

Caching/refresh:
- `resolveTargets = makeStaleWhileRevalidate(discoverTargets, "60 seconds")`:
  shared scan survives caller cancellation, monotonic TTL, warm reads return stale data
  while scope-owned bounded refresh (30s REFRESH_TIMEOUT inside helper) runs.
- Service `resolveTargets` simply returns that effect each call (no extra caching layer).
- `layer = Layer.effect(RemoteOpenTargets, make)` -> explicit constructor/factory; Rust
  caller wires shared stale-while-revalidate cache around `discover_targets`.

## Tests to port (`RemoteOpenTargets.test.ts`, 6 cases)

Fixtures: `TAILSCALE_STATUS_JSON` Self DNSName `bb-1.tail1234.ts.net.`, TailscaleIPs
`["100.64.1.2"]`; status/prefs command outputs (`debug prefs` includes ControlURL,
RunSSH, WantRunning); net mock ipv4/ipv6/tailnet flags per host; hostname `bb-1`;
username `t3-user` or `null`.

1. advertises nothing when no sshd accepts and Tailscale SSH is off -> `[]`
   (status up, RunSSH false, ipv4/ipv6 false).
2. advertises only tailnet name when Tailscale SSH serves without sshd -> `[{kind:"tailscale",
   host:"bb-1.tail1234.ts.net", username:"t3-user"}]`.
3. advertises tailnet name when sshd listens only on tailnet address (`tailnet: true`,
   RunSSH false) -> same tailscale target.
4. ignores stored RunSSH after `tailscale down` (status up exit 0 but prefs
   WantRunning false, RunSSH true) -> `[]`.
5. drops tailnet name after `tailscale down` while sshd listens (status Stopped with
   Self Online false, ipv4 true) -> `[{kind:"mdns", host:"bb-1.local",
   username:"t3-user"}]`.
6. accepts sshd bound to IPv6 loopback only (ipv6 true, tailscale down) ->
   `[{kind:"mdns", host:"bb-1.local", username:"t3-user"}]`.

Port all 6 cases once `read_tailscale_status` / `read_tailscale_ssh_enabled` land; tests
need injectable net listener, process runner outputs, hostname/username, and fake
stale-while-revalidate clock (use existing stale helper tests pattern).

## Branch

- Branch: `docs/2309-remote-open-targets-analysis` (docs only because blocked).
- File: `docs/rust-ports/2309-remote-open-targets-analysis.md`.
