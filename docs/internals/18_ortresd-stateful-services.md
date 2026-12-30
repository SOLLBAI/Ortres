# Long-lived services in ortresd

`ortresd` is the whole server. It owns the services that hold live state: terminals, preview tabs,
device sessions, local engines, peer links, the relay tunnel, and the resource monitor.

## One owner per live service

A service with live state has exactly one owner. A second copy of it, in another process or a second
instance in this one, creates two independent states: for example, two preview automation brokers
would send one agent's calls to different tabs. Every transport (RPC, MCP, cleanup) uses the same
instance.

One server owns a home at a time. It holds a lock on `server-owner.sqlite`
([server_ownership.rs](../../rust/crates/ortresd/src/server_ownership.rs)), which releases with the Node server also take.

## First start without Node

Before the first `ortresd --without-node` start changes a home that the Node server used, it takes one full
copy beside the database under `userdata/without-node-backups/first-start-<time>/`. It copies
`statev2.sqlite` through the SQLite backup API of `ortres-db` (not as a file copy), `settings.json`,
`keybindings.json`, `secrets/`, `environment-id`, `mtls/`, `themes/` and `agent-profiles/`. It does
not copy `attachments/`, caches or logs; `copy.json` in the copy records the version, time, what was
copied and what was not. Files keep the permissions of their originals, the copy only gets its final
name after it is complete, and an unfinished copy is removed and made again on the next start. The
`userdata/server-owner-kind.json` marker records that Rust owns the home, and a start with it makes
no copy. A release with the Node server removes the marker, so the next start copies again; releases
from before that rule leave it. Free space for the whole copy is checked first; a start without enough space refuses and changes nothing.

## State that outlives a process

Terminal history logs and the preview profile catalog are files in the server state directory.
Two writers corrupt history replay and profile state even when no request overlaps. Existing files
must stay readable so users keep their terminal history and browser profiles.

`serverEpoch` in preview tab ids is generated once per process and returned by `preview.list`.
Clients persist tab ids with that epoch, so the service that mints and lists preview tabs is the one
that stamps them.

## External processes and platform binaries

Several services are mostly orchestration around programs that are not part of `ortresd`: the
Node/npm device toolchain (`expo-device-hub`, `agent-device`), `cloudflared`, local inference
engines, the resource-monitor binary, and the [JavaScript SDK helper](../../apps/server/src/jsHelper.ts)
that runs Cursor, Muse and speech with the user's own Node or else the desktop app's runtime
([js_helper.rs](../../rust/crates/ortresd/src/without_node/js_helper.rs)). Keep their pinned versions, checksums, install locks
and timeouts. Any new outbound request is governed by
[network-calls.md](../user/network-calls.md).

The resource monitor and the preview browser talk to the desktop app over Electron's private pipe.
A headless server reports desktop metrics and browser state as unavailable.

No allowed Rust crate drives a browser the way the preview tools need, so `preview/devtools_browser`
implements the required part of Playwright over CDP. Selectors, actionability checks and
accessibility trees run Playwright's own page script, vendored unchanged: agents depend on its exact
answers and error texts, and it only works with the matching version of the code that calls it.
