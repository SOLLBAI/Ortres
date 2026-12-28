# Scenario suite: Node vs ortresd

Replays real user flows over the same WebSocket RPC API against both servers and compares the
results. The Node server is `apps/server/src/bin.ts`; `ortresd` runs it as a sidecar the same way
the shipped binary does. Each backend gets a fresh data directory, a fresh git workspace, and the
free `Replay (dev)` ACP agent, so the suite needs no model or network access. The servers get empty
`gh`, `glab` and `az` configurations and a dead proxy for everything but loopback.

## Run

```sh
# Both servers, with output comparison:
node rust/tools/scenarios/run.mjs \
  --backend both \
  --ortresd rust/target/release/ortresd

# One server while developing:
node rust/tools/scenarios/run.mjs --backend node
node rust/tools/scenarios/run.mjs --backend ortresd --ortresd rust/target/debug/ortresd

# One flow and a machine-readable report:
node rust/tools/scenarios/run.mjs --flows approval-and-diff --out results.json
```

The runner exits `0` only when every selected flow passes on every selected backend and, with
`--backend both`, the normalized step outputs match. `--verbose` prints server logs and stack
traces; `--keep` keeps the temporary data directories.

## Flows

| Flow                         | What it drives                                                                                                                                                                                                                                                          |
| ---------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `open-project-dispatch-turn` | Create a project, list and read its files, launch a thread with a replay model, wait for the turn, dispatch a second message, and compare both thread projections.                                                                                                      |
| `approval-and-diff`          | Launch an approval-mode thread, wait for the pending runtime request, edit a workspace file, accept the request, then compare `getTurnDiff` and `getFullThreadDiff`.                                                                                                    |
| `switch-branch`              | `vcs.createRef` with `switchRef`, `vcs.switchRef` back to `main`, and `vcs.listRefs`, checking the repository's `HEAD` after each write.                                                                                                                                |
| `terminal-command`           | Open a PTY in the first flow's thread, observe its snapshot, write a command that builds the marker from separate pieces so the PTY echo cannot satisfy the check, wait for the output, and close it. Runs on ortresd only: Node alone has no terminals.                |
| `preview-tabs`               | Follow the preview events while a desktop tab is opened, resized, zoomed, reported on and closed, and list the tabs through both servers.                                                                                                                               |
| `server-reads`               | `server.getHostResources`, `server.discoverSourceControl` and the first `subscribeResourceMonitor` item, then unsubscribe: both servers report the same field names and types and the same tools as available or missing. Readings and versions are not compared.       |
| `linked-environments`        | With two servers: list and unlink with nothing linked, refuse a link while the setting is off and to a closed port, then link the second server with a pairing code, list and unlink it.                                                                                |
| `change-settings`            | Follow the server config, change a setting and store a made-up speech key, wait until subscribers hear of it, compare the answer, `settings.json` and the stored key, then put both back.                                                                               |
| `model-servers`              | Add a made-up model server on a free port, probe it at once, check whether its model reads images, wait until subscribers of the server config hear of it, then remove the server.                                                                                      |
| `check-secret`               | Add a made-up 1Password account, check a source that is no 1Password reference, so that `op` never runs, compare the answer, then remove the account.                                                                                                                   |
| `usage-limit-source`         | Add a made-up hub on a free port, wait until subscribers hear its limits, redeem a reset credit once, wait for the new limits, ask for a source that does not exist, then remove the hub.                                                                               |
| `provider-sign-in`           | With a fake ACP agent: subscribe, start, complete (refused), respond, log out, then cancel a second start, and wait for Node to show each change of the account and for every agent to end. Asks also for an instance neither server has, which ortresd leaves to Node. |
| `relay-and-sign-in`          | `cloud.getRelayClientStatus`, and `sourceControl.signInCancel` and `signOut` with nobody signed in. Nothing is installed or signed in.                                                                                                                                  |
| `pull-request-refreshes`     | Follow the pull request refreshes, invalidate everything and wait for a new revision, then list the pull requests of a project without a remote. Asks no host.                                                                                                          |
| `codex-turns`                | On a server of its own with a Codex instance: a message, a command that is approved, one that is refused, a stop in a running turn, and a message in the same native thread after the server restarts.                                                                  |
| `claude-turns`               | On a server of its own with a Claude instance: a message, a command that is approved, one that is refused, a stop in a running turn, and a message in the same native session after the server restarts.                                                                |

## Architecture

- `run.mjs` parses flags, starts each backend sequentially, runs the flows, normalizes outputs,
  and compares Node's steps with ortresd's. It also writes the optional JSON report.
- `harness.mjs` owns process and protocol plumbing: sanitized environment, git fixture creation,
  `settings.json` seeding for `devReplay`, server startup and shutdown, token/ticket auth, a raw
  Effect RPC WebSocket client (streaming chunks are acknowledged), value normalization, and deep
  equality.
- `flows.mjs` describes the user flows as deterministic operations. IDs are fixed per flow so
  both backends receive identical requests; thread streams are read event-driven with
  `orchestration.subscribeThread` rather than by polling.
- `codex-flow.mjs` drives `fake-codex.mjs`, which stands in for `codex app-server`. Its server gets an
  empty user home and has that program first on `PATH`, and the flow fails when Codex starts with any
  other `CODEX_HOME`.
- `claude-flow.mjs` does the same with `fake-claude.mjs`, which stands in for the stream-json mode of
  the Claude CLI and keeps its transcripts where the SDK looks for them. No Claude or Anthropic
  variable of the machine reaches the server.
- Volatile values (temporary paths, timestamps, PIDs, generated IDs) are masked by
  `createNormalizer`; everything else must match byte-for-byte at the JSON level. Each flow also
  asserts its own expected outcome, so a flow cannot pass by returning the same broken result on
  both servers.

The suite uses only Node built-ins and runs on Linux, macOS, and Windows. CI runs it on the Linux
job of `.github/workflows/rust-workspace.yml` after the release `ortresd` build.
