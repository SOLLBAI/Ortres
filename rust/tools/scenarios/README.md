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

# t3 starting ortresd itself, as `t3 serve` does with ORTRES_ORTRESD=1:
node rust/tools/scenarios/run.mjs --backend t3 --ortresd rust/target/debug/ortresd

# Started as the desktop app starts them, without the app:
node rust/tools/scenarios/run.mjs --backend desktop --ortresd rust/target/debug/ortresd

# One flow and a machine-readable report:
node rust/tools/scenarios/run.mjs --flows approval-and-diff --out results.json
```

The runner exits `0` only when every selected flow passes on every selected backend and, with
`--backend both`, the normalized step outputs match. `--verbose` prints server logs and stack
traces; `--keep` keeps the temporary data directories.

## Flows

| Flow                         | What it drives                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `open-project-dispatch-turn` | Create a project, list and read its files, launch a thread with a replay model, wait for the turn, dispatch a second message, and compare both thread projections.                                                                                                                                                                                                                                                                                            |
| `approval-and-diff`          | Launch an approval-mode thread, wait for the pending runtime request, edit a workspace file, accept the request, then compare `getTurnDiff` and `getFullThreadDiff`.                                                                                                                                                                                                                                                                                          |
| `switch-branch`              | `vcs.createRef` with `switchRef`, `vcs.switchRef` back to `main`, and `vcs.listRefs`, checking the repository's `HEAD` after each write.                                                                                                                                                                                                                                                                                                                      |
| `terminal-command`           | Open a PTY in the first flow's thread, observe its snapshot, write a command that builds the marker from separate pieces so the PTY echo cannot satisfy the check, wait for the output, and close it. Runs on ortresd only: Node alone has no terminals.                                                                                                                                                                                                      |
| `preview-tabs`               | Follow the preview events while a desktop tab is opened, resized, zoomed, reported on and closed, and list the tabs through both servers.                                                                                                                                                                                                                                                                                                                     |
| `server-reads`               | `server.getHostResources`, `server.discoverSourceControl` and the first `subscribeResourceMonitor` item, then unsubscribe: both servers report the same field names and types and the same tools as available or missing. Readings and versions are not compared.                                                                                                                                                                                             |
| `server-config`              | Ask `server.getConfig` twice and compare all it says of the server, its settings and this machine. Of the providers only their ids are compared, as Node still runs them.                                                                                                                                                                                                                                                                                     |
| `linked-environments`        | With two servers: list and unlink with nothing linked, refuse a link while the setting is off and to a closed port, then link the second server with a pairing code, list and unlink it.                                                                                                                                                                                                                                                                      |
| `change-settings`            | Follow the server config, change a setting and store a made-up speech key, wait until subscribers hear of it, compare the answer, `settings.json` and the stored key, then put both back.                                                                                                                                                                                                                                                                     |
| `model-servers`              | Add a made-up model server on a free port, probe it at once, check whether its model reads images, wait until subscribers of the server config hear of it, then remove the server.                                                                                                                                                                                                                                                                            |
| `check-secret`               | Add a made-up 1Password account, check a source that is no 1Password reference, so that `op` never runs, compare the answer, then remove the account.                                                                                                                                                                                                                                                                                                         |
| `usage-limit-source`         | Add a made-up hub on a free port, wait until subscribers hear its limits, redeem a reset credit once, wait for the new limits, ask for a source that does not exist, then remove the hub.                                                                                                                                                                                                                                                                     |
| `provider-sign-in`           | With a fake ACP agent: subscribe, start, complete (refused), respond, log out, then cancel a second start, and wait for Node to show each change of the account and for every agent to end. Asks also for an instance neither server has, which ortresd leaves to Node.                                                                                                                                                                                       |
| `relay-and-sign-in`          | `cloud.getRelayClientStatus`, and `sourceControl.signInCancel` and `signOut` with nobody signed in. Nothing is installed or signed in.                                                                                                                                                                                                                                                                                                                        |
| `pull-request-refreshes`     | Follow the pull request refreshes, invalidate everything and wait for a new revision, then list the pull requests of a project without a remote. Asks no host.                                                                                                                                                                                                                                                                                                |
| `codex-turns`                | On a server of its own with a Codex instance: a message, a command that is approved, one that is refused, a stop in a running turn, a message in the same native thread after the server restarts, two MCP calls with token usage and rate limits, two turns that end in an error, an app-server that exits in a turn, and a launch in a new worktree, sent twice.                                                                                            |
| `codex-output`               | On a server of its own with a Codex instance: follow a command while it prints, from the start and from the middle, until it ends.                                                                                                                                                                                                                                                                                                                            |
| `codex-suggestions`          | On such a server with prompt suggestions on: follow what Codex suggests after three turns, of which one suggestion is not for the user.                                                                                                                                                                                                                                                                                                                       |
| `codex-limit`                | Reach the plan's limit: the server goes on after the reset, and for another thread the user chooses to wait. Both threads get a title from the model.                                                                                                                                                                                                                                                                                                         |
| `scheduled-tasks`            | A task that falls due while the server is down runs once: at the next start, on Node without ortresd, and back again. Then a run by hand, a webhook sent twice, a paused one, and the end of a task with its thread.                                                                                                                                                                                                                                          |
| `thread-branch-sync`         | Switch the branch of a worktree twice and wait until both of its threads name the new one, each time once.                                                                                                                                                                                                                                                                                                                                                    |
| `mcp-tools`                  | Show a page and a message of an ACP agent that reports its `/mcp` calls without their results, also after a restart. Show an MCP app of a Codex turn, answer what it asks for, sign a server in, and refuse both once the session ended.                                                                                                                                                                                                                      |
| `claude-turns`               | On a server of its own with a Claude instance: a message, a command that is approved, one that is refused, a stop in a running turn, a message in the same native session after the server restarts, a tool call that succeeds and one that fails, a subagent, a plan and its implementation, a question to the user, token usage and rate limits, and a turn that ends in an error, a usage limit, a lost sign-in or a dead CLI, followed by one that works. |
| `claude-asks`                | Questions with their answers, a plan in plan mode that is approved, a message that steers a running turn, and a restart.                                                                                                                                                                                                                                                                                                                                      |
| `claude-tasks`               | A subagent, and a background task whose end makes Claude speak by itself; then a message and a restart.                                                                                                                                                                                                                                                                                                                                                       |
| `claude-workflow`            | A workflow of Claude that the user stops with `orchestration.stopWorkflow`, a second stop that fails, and a message.                                                                                                                                                                                                                                                                                                                                          |
| `claude-limits`              | A tool of an MCP server from the shared library, allowed and refused; `/compact`; a usage limit with its reset time.                                                                                                                                                                                                                                                                                                                                          |
| `opencode-turns`             | The same with OpenCode 1.x, and a question that is answered.                                                                                                                                                                                                                                                                                                                                                                                                  |
| `opencode2-turns`            | The same with OpenCode 2.x, and a question that is answered.                                                                                                                                                                                                                                                                                                                                                                                                  |
| `kiro-turns`                 | The same with Kiro.                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `grok-turns`                 | The same with Grok, and a question that is answered.                                                                                                                                                                                                                                                                                                                                                                                                          |
| `fx-turns`                   | The same with fx.                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `pi-turns`                   | The same with Pi, and a question that is answered.                                                                                                                                                                                                                                                                                                                                                                                                            |
| `omp-turns`                  | The same with OMP, and a question that is answered.                                                                                                                                                                                                                                                                                                                                                                                                           |
| `cursor-turns`               | The same with Cursor through its Node worker. Cursor asks for no approval, so its command runs at once.                                                                                                                                                                                                                                                                                                                                                       |
| `antigravity-turns`          | On a server of its own with an Antigravity instance: a message before a sign-in, a command that is approved, one that is refused, an edit that is shown before it is approved, a prompt that fails, a stop, a message while a second account signs in, and messages in the same native session as that account, also after a restart.                                                                                                                         |
| `acp-session-import`         | On a server of its own with fake ACP agents: imports of their sessions, first, repeated, refused and without a readable history, and the threads they make.                                                                                                                                                                                                                                                                                                   |
| `project-doors`              | Create a project of the same folder over HTTP and over the client's connection at once, several times; then change a project through one and read or delete it through the other.                                                                                                                                                                                                                                                                             |
| `thread-attachments`         | Send, queue, edit, answer and launch with files, and see which files each thread keeps and what is refused.                                                                                                                                                                                                                                                                                                                                                   |
| `thread-forwarded`           | Send what a client seldom sends: agent profiles, folders to prepare, delegated tasks, merges, pull requests, issues and automatic settling.                                                                                                                                                                                                                                                                                                                   |
| `thread-queue`               | Queue two messages behind a running turn, edit one, answer the question, and see all three run in order.                                                                                                                                                                                                                                                                                                                                                      |
| `thread-steer`               | Steer a turn that waits for an answer, then answer the question of the new one.                                                                                                                                                                                                                                                                                                                                                                               |
| `thread-stop`                | Stop a turn that waits for an answer, resume the queue and send another message.                                                                                                                                                                                                                                                                                                                                                                              |
| `thread-approval`            | Accept a permission request in one thread and decline one in another.                                                                                                                                                                                                                                                                                                                                                                                         |
| `thread-rollback`            | Roll a thread with its own worktree back to its first checkpoint, files included.                                                                                                                                                                                                                                                                                                                                                                             |
| `thread-fork`                | Fork a thread and go on in both.                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `thread-archive`             | Settle, archive and unarchive a thread, then send a message in it.                                                                                                                                                                                                                                                                                                                                                                                            |
| `thread-delete`              | Delete a thread, then a project with a thread whose turn still runs.                                                                                                                                                                                                                                                                                                                                                                                          |
| `thread-methods`             | Read the output of a command, ask for a suggested prompt, force stop a turn and go on in its thread, and see what each method refuses: a wrong run, command, workflow or thread.                                                                                                                                                                                                                                                                              |
| `thread-launch`              | Launch a thread twice with one command id, then launch one in a new worktree and cancel its setup.                                                                                                                                                                                                                                                                                                                                                            |
| `thread-restart`             | Restart the server in the middle of a turn with a message in the queue, find every other thread unchanged, then resume the queue.                                                                                                                                                                                                                                                                                                                             |
| `thread-owners`              | The same restart, but to a Node server without ortresd, and then back. An archived thread stays archived and usable, and of a deleted one no text comes back.                                                                                                                                                                                                                                                                                                 |

## Threads in ortresd

With `ORTRES_RUST_ORCHESTRATOR=1`, ortresd runs the threads instead of its Node sidecar. The
`thread-*` flows decide whether that may be turned on, so with `--backend both` they, the
Codex flows and the Claude flows run a third time with it, on a fresh home, as `ortresd-threads`. Node keeps the threads when ortresd cannot run them,
and then the runner prints `SKIPPED, not tested` with the reason: that is not a pass. With
`--rust-orchestrator`, all flows run on ortresd with the switch, and it is an error when ortresd does
not take the threads over.

These flows compare what subscribers and `getThreadProjection` tell a client, and the rows of the
orchestration tables. `thread-tables.mjs` evens out times, counters, generated ids, defaults of the contract that Node does not store, the order of
records that do not depend on each other, and how a streamed text was cut. The order of the events of
one record, and which record a row names, still count; `node --test
rust/tools/scenarios/thread-tables.test.mjs` proves both.

## ChatGPT sign-in

```sh
cargo build -p ortresd --features fake-openai   # in rust/
node rust/tools/scenarios/chatgpt.mjs --ortresd rust/target/debug/ortresd
node rust/tools/scenarios/chatgpt.mjs --node-only
```

`chatgpt.mjs` compares nothing. It runs Node and ortresd on one home, as the desktop does, and
checks that a refresh token is never spent twice and that the user stays signed in: over a sign-in,
a Codex session, a renewal in that session, a killed ortresd, a restart and a sign-out. At the end
it searches all output, answers and files of both for every token that was given out.

- `fake-openai.mjs` takes each code and refresh token once. `fake-codex.mjs` is the Codex.
- ortresd finds the fake OpenAI through `ORTRESD_FAKE_OPENAI`, which only a debug build with the
  feature `fake-openai` reads. The feature does not compile in a release build, and
  `scripts/ortresd-fake-openai.test.ts` keeps it out of the builds that are shipped.
- Node has no such setting: `fake-openai-reroute.mjs` is loaded before the server and sends its
  OpenAI requests to the fake one. It refuses any other machine and a home that is not temporary.

A killed server leaves the lock of the connection, which the next one takes over after two minutes.
The scenario makes the lock that old instead of waiting.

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
- `provider-flows.mjs` has one conversation for the agents that need nothing of their own.
  `fake-opencode.mjs` is `opencode serve`, 1.x or 2.x; `fake-acp-providers.mjs` is Kiro, Grok and fx;
  `fake-pi.mjs` is Pi and OMP; `fake-cursor.cjs` replaces Cursor's SDK in Node's worker. Each flow also records the usage the agent reported. A call that a
  fake does not know fails the flow.
- `claude-daily-flow.mjs` drives the same program on servers of its own, and compares what its threads
  leave like `thread-flows.mjs`. `turnsByWord` in `fake-claude.mjs` says which words do what.
- `thread-flows.mjs` drives the threads and `thread-tables.mjs` reads and evens out what they leave.
  The two restart flows come last, since they also check the threads of the flows before them.
- Volatile values (temporary paths, timestamps, PIDs, generated IDs) are masked by
  `createNormalizer`; everything else must match byte-for-byte at the JSON level. Each flow also
  asserts its own expected outcome, so a flow cannot pass by returning the same broken result on
  both servers.

The suite uses only Node built-ins and runs on Linux, macOS, and Windows. CI runs it on the Linux
job of `.github/workflows/rust-workspace.yml` after the release `ortresd` build, and `chatgpt.mjs`
after the tests of ortresd, with the binary they built.
