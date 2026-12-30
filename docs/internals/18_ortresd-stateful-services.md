# Long-lived services in ortresd

Phase C moves RPC methods from Node to `ortresd` one group at a time while the Node sidecar
keeps answering everything Rust does not. Per-method forwarding is safe for pure functions and
database reads, but not for services that own live state (PTYs, browser tabs, device sessions,
child processes, peer link secrets) or that are used by Node code other than the RPC handler.

The split plan lives in #1452 (C26 preview, devices, local engines, cloud relay, peer links,
resource monitor). This page records the rule that constrains how that phase may be cut.

## One owner per live service

A service with live state must be owned by exactly one process. Moving a subset of its RPC
methods to Rust while Node still runs the service creates two independent states:

- `PreviewManager`'s tab registry and `serverEpoch` are shared with MCP preview automation,
  resource cleanup and `ServerBrowser`; ortresd holds them, and with them the profile catalog
  clients report. `ServerBrowser` owns the Playwright/CDP runtime and each profile's data.
- `DeviceService` backs the device MCP toolkit, the authenticated `/api/device-hub` proxy and
  resource cleanup. Its toolchain deliberately runs npm/Node tools (`expo-device-hub`,
  `agent-device`); Rust orchestrates those tools and does not replace them. It exists only in
  ortresd: a Node server running alone reports the devices as failed.
- `LocalEngineManager` owns spawned engine processes and log rings, and `saveConfig` writes
  server settings. It exists only in ortresd: a Node server running alone answers
  `localEngines.*` with an error.
- `ResourceMonitor` merges the native monitor child with the desktop host channel and is read by
  terminal subprocess inspection, diagnostics, provider attribution and background power policy. It
  exists only in ortresd: a Node server running alone reports it as unavailable. Node holds the
  desktop's control descriptor, so ortresd tells it over `internal.resources.run` while anybody
  streams the monitor, and Node asks the desktop for samples.
- Server updates stay in Node. It alone holds the service launcher's channel and the desktop's
  control descriptor, and an update ends both processes, so a lost reply could not be told from a
  refused one. ortresd answers the update methods only where neither exists and nothing can start.
- Node owns the repaired `PATH`. Source control discovery in ortresd has Node read the login shell
  again and takes the result, so both processes keep resolving the same tools.
- `PeerLinks`, `PeerThreadRelay`, `PeerLinkRequests` and the pairing issuer depend on the secret
  store, auth sessions, orchestration turn items/notifications and the MCP OAuth endpoint.
- `RelayClient` status/install is part of the same lifecycle as `CloudLink` and
  `RelayClientLedger`; installing or resolving the relay client without the tunnel owner leaves
  the two disagreeing about which process is active.

## Who starts ortresd

The desktop app starts ortresd for the servers it runs. Anywhere else `t3` starts it as its own
child ([OrtresdProcess.ts](../../apps/server/src/ortresd/OrtresdProcess.ts)), and only when
`ORTRES_ORTRESD=1` asks for it. `t3` cannot be the child instead: it holds the service launcher's IPC
channel, which an update needs. Rules that are easy to break:

- One ortresd per database. `t3` starts none behind another parent, and its ortresd holds a lock
  file beside the database until its process is gone. A new server waits for that lock with the
  switch off too, since the last server may have had it on.
- A server cannot go on without the ortresd it started with: services settle their owner once per
  run. So `t3` exits after a crash instead of starting another one, and leaves the restart to the
  service manager or the user. After a second crash within minutes, that version runs without
  ortresd until another version or a start with the switch off clears the record.
- The first start of an update never falls back to Node alone. It fails, so the launcher rolls back.
- Behind ortresd the server's own listener is internal. Take addresses to publish from
  `localListener`, never from `HttpServer`.

## First start without Node

Before the first `ortresd --without-node` start changes a home that Node used, it takes one full
copy beside the database under `userdata/without-node-backups/first-start-<time>/`. It copies
`statev2.sqlite` through the SQLite backup API of `ortres-db` (not as a file copy), `settings.json`,
`keybindings.json`, `secrets/`, `environment-id`, `mtls/`, `themes/` and `agent-profiles/`. It does
not copy `attachments/`, caches or logs; `copy.json` in the copy records the version, time, what was
copied and what was not. Files keep the permissions of their originals, the copy only gets its final
name after it is complete, and an unfinished copy is removed and made again on the next start. The
`userdata/server-owner-kind.json` marker records that Rust owns the home, and a start with it makes
no copy. A Node server removes the marker, so the next start without Node copies again; releases
from before that rule leave it. Free space for the whole copy is checked first (also before the database backup of
`orchestrator_runtime/takeover.rs`); a start without enough space refuses and changes nothing.

## What has moved

Terminals moved as a whole. ortresd owns every shell and history file, and Node's `TerminalManager`
is a proxy over the internal channel
([OrtresdTerminals.ts](../../apps/server/src/ortresd/OrtresdTerminals.ts)). Node starts no shell:
without an ortresd that has pseudo terminals, opening one fails and says why. Node keeps the
workspace lease, the restore of a missing worktree and the provider environments with their
secrets, and ortresd asks for them. `withWorkspaceLease` is not a
cross-process lock, so ortresd holds Node's while a shell starts, and gives it back before Node
restores a worktree. The thread's turn is kept meanwhile, so no other launch or close of the thread
comes between the restore and the start.

Project clones moved as a whole too, but ortresd can only hold them when it has git and may read the
hosts' settings. It settles that once per run, before the first client, and Node's
`ProjectCloneTracker` asks it on every call
([OrtresdProjectClones.ts](../../apps/server/src/ortresd/OrtresdProjectClones.ts)), so the list of
clones is never split. A clone from a host whose secrets only Node can read is prepared in Node and
then run in ortresd. A missing answer never counts as "no clone", since a thread would start in half
a checkout, and Node keeps asking until a deleted project's clone has stopped.

Preview sessions moved without the browser that draws the server's tabs. ortresd holds the sessions
and the broker that hands an agent's request to a browser, and Node's `PreviewManager` and
`PreviewAutomationBroker` are proxies
([OrtresdPreviews.ts](../../apps/server/src/ortresd/OrtresdPreviews.ts)), so `ServerBrowser`, the MCP
tools of both processes and cleanup use the same ones. The broker remembers each agent's current tab,
so two brokers would send one agent's calls to different tabs. Three things that held inside one process now cross the
channel: `ServerBrowser` reserves a tab before clients hear of it, so Node opens in two steps;
statuses must arrive in the order they were made, so Node sends one change at a time; and ortresd
asks Node to unload a page before it removes the session.

When a service is shared, the first task is the ownership decision, not the RPC handler. Either
the whole service moves to Rust (and Node consumers are migrated or call Rust over an internal
channel, as `VcsStatusBroadcaster` does), or the RPCs stay forwarded until the service moves.
There is no safe middle state.

A database table can be shared more loosely, because WAL readers in the other process see every
commit. The task and team workspace tables have one writer, ortresd, which also announces each
change; Node's services read the file themselves but send every write to ortresd
([OrtresdTables.ts](../../apps/server/src/ortresd/OrtresdTables.ts)). Which process writes is
settled once per run: a database ortresd cannot use is Node's until both restart. A write whose
answer is lost fails and is never repeated, since it may already be stored.

The orchestration tables cannot be shared that way: their writers also run the agents, so ortresd
takes all of them or none. `ORTRES_RUST_ORCHESTRATOR` asks for it and is off by default. Node asks
once per run, after its migrations and before it builds anything that uses the database, so there is
never a running writer to stop
([OrtresdOrchestration.ts](../../apps/server/src/ortresd/OrtresdOrchestration.ts)). Two rules keep
one owner when a process dies
([takeover.rs](../../rust/crates/ortresd/src/orchestrator_runtime/takeover.rs)):

- ortresd holds a lock of its own from before its answer until its process ends, because Node's
  `server-owner.sqlite` is free as soon as Node is gone. Everything that takes that lock then waits
  for ortresd's.
- ortresd writes only after Node confirmed the answer, and a Node that lost the answer ends instead
  of guessing.

An Ortres release from before this lock does not look at it. Started on the same home after Node
ended and before its ortresd did, it runs beside that ortresd. ortresd gives its agents, engines and
terminals 10 seconds to stop, so the gap is normally that long at most, but nothing ends an ortresd
that hangs or is suspended. SQLite keeps the file itself intact. The older release, though, takes the
runs still in progress for interrupted and may continue them while ortresd's agents still work in
the same folders, an effect may run twice, and the history can mix what both wrote. It takes an older
release, the switch and a restart within the gap, such as a downgrade; waiting until no `ortresd`
process is left avoids it.

Before ortresd takes over it copies the database to `orchestration-backups` beside it. Without a
checked copy it refuses, and Node goes on. To go back, stop Ortres, unset the variable, move the
database and its `-wal` and `-shm` files away, and put the copy in its place; what was done since the
copy is then missing. No version of ortresd takes over yet: it refuses until it can run every part.

## State that outlives a process

Terminal history logs and the preview profile catalog are files in the server state directory.
Two writers corrupt history replay and profile state even when no RPC overlaps. File ownership
must switch in the same change as the service ownership; existing files must stay readable so
users keep their terminal history and browser profiles.

`serverEpoch` in preview tab ids is generated once per process and returned by `preview.list`.
Clients persist tab ids with that epoch, so the RPCs that mint and list preview tabs cannot move
independently of the service that stamps them.

## External processes and platform binaries

Several C26 services are mostly orchestration around binaries Rust does not own: the Node/npm
device toolchain, `cloudflared` downloads (pinned version and checksums in
`packages/shared/src/relayClient.ts`), local inference engine binaries, and the native
resource-monitor binary that is already Rust. The Rust port must keep the same pinned versions,
checksums, install locks and timeouts. Any new outbound request from Rust is governed by
`docs/user/network-calls.md`.

`DesktopHostChannel` (resource monitor) and `DesktopBrowserChannel` (preview) carry Electron's
private pipe protocol. Their Rust counterparts need a native-app host channel; a headless
`ortresd` server reports desktop metrics and browser state as unavailable, as the Node server
does without a desktop host.

## Server-side browser automation

`ServerBrowser` is built on `playwright-core` and drives Chromium over CDP for contexts, pages,
screencast, downloads, dialogs, PDF and PDF navigation. In production it still runs in Node. There it
is the host of ortresd's automation broker, reads the reported profiles from ortresd, and deletes a
profile's data when ortresd asks for `preview.clearProfile`.

No allowed Rust crate provides this, so `preview/devtools_browser` implements the required part of
Playwright over CDP. Selectors, actionability checks and accessibility trees run Playwright's own
page script, vendored unchanged: agents depend on its exact answers and error texts, and it only
works with the matching version of the code that calls it. Recordings, downloads and file choosers
are not there yet, and nothing in production uses it until they are.

## Porting order constraints

Pure pieces port independently and should land first, such as preview session/page helpers. Service migrations follow dependencies that already
freeze state ownership:

| Service        | Must follow                                                                            |
| -------------- | -------------------------------------------------------------------------------------- |
| Local engines  | settings write ownership (C16)                                                         |
| Server browser | CDP decision                                                                           |
| Peer links     | auth/session and secret store (C15), orchestration writes (C3/C18), MCP endpoint (C23) |
| Cloud relay    | relay client, ledger and `CloudLink` lifecycle moved together                          |

The per-method R issues are the implementation checklist once a service's owner is settled; they
are not safe to hand out before that decision.
