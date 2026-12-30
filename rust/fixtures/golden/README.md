# RPC golden results

`apps/server/scripts/rust-rpc-golden.ts` calls given RPC methods on a running server and writes
one result per case, so a Rust port can be compared with Node exactly. The companion session
recordings live in `rust/fixtures/ws/`.

## Run against a throwaway server

Use a fresh temporary base directory, never `~/.t3/userdata` or `~/.ortres/userdata`. Start the
server through `closed-server.mjs`: a bare one uses the `gh` sign-in of this machine and its
network.

```sh
tmp="$(mktemp -d)"
node rust/tools/scenarios/closed-server.mjs --base-dir "$tmp" --port 38981 --no-browser
node rust/tools/scenarios/closed-server.mjs auth session issue --base-dir "$tmp" --token-only > "$tmp/token"

cd apps/server
node scripts/rust-rpc-golden.ts \
  --url http://127.0.0.1:38981 \
  --token-file "$tmp/token" \
  --cases "$tmp/cases.json" \
  --out "$tmp/out.ndjson"
```

`cases.json` is an array of `{"name":"...","method":"...","payload":{...}}`; leave `payload` out
for methods that take none. Each output line is `{"name","method","payload","exit"}`, where
`exit` is `{"ok": ...}` or `{"err": <cause>}`. Stream methods (marked `"stream": true` in
`rust/schema/index.json`) stop after 20 chunks and write `{"ok":{"chunks":[...]}}`.

`--frame-parts` adds `&frameParts=1` to the WebSocket URL.

## Committing results

Never commit a token, a full personal path, or a raw `out.ndjson` produced against a real home
directory. Redact paths and secrets before adding a result to this directory.

## `vcs.pull_switch`

`vcs.pull_switch/node.ndjson` holds Node's answers to `vcs.pull`, `vcs.switchRef` and
`vcs.createRef` with `switchRef: true`, recorded in local repositories with a bare `origin.git`
and no network. The test `vcs_write::tests::build_pull_switch_recording_repositories` (ignored)
builds them, in the empty folder named by `ORTRESD_GOLDEN_REPOS`; the remotes are the relative
`../origin.git`, so git's output names no absolute path. Paths are redacted to `<repos>/`.
`vcs_write::tests::pulls_and_switches_like_node_in_the_recorded_cases` rebuilds the same
repositories and replays the cases.

## `tasks` and `teamWorkspace`

Each is one sequence of requests over all of the group's write methods, recorded on an empty
database: later cases depend on what earlier ones stored, so record them again as a whole. Times
and generated update ids are masked when compared.

## `provider.chatgpt.handoff.subscribe`

A valid request makes Node ask OpenAI for its sign-in configuration, so record these cases only on
a server that cannot reach the network. They hold the sign-in up to its failure there. On macOS,
start the server through `sandbox-exec -f only-this-machine.sb` with this profile:

```
(version 1)
(allow default)
(deny network-outbound)
(allow network-outbound (remote ip "localhost:*"))
(allow process-exec (literal "/bin/ps") (with no-sandbox))
```

The flow id and the expiry are masked when compared, and a state sent twice in a row counts once.

## `vcs.createWorktree`, `vcs.removeWorktree` and `workspace.addTaskFolderRepository`

`worktree.*` are single worktrees of one repository, replayed by `vcs_write::tests`. `folder.*` and
`add.*` are one sequence over a project that tracks repositories, replayed in this order by
`workspace::task_folders::rpc`: folders made, repositories added, folders removed. `stderrLength`
is left out of the comparison, since Git's own words differ between its versions.

`worktree.projectFile.*` check out a branch `pf/comment`, `pf/trailing` or `pf/invalid` of that
repository. Each adds `extra.txt`, the pattern file `sparse` (`/a.txt`) and a `t3.json` that names
it, with a comment, with a trailing comma, or with `"defaultThreadEnvMode": 1`, which makes the file
invalid. Node's worktrees of the first two held `a.txt` alone, the third every file.

## `server.getNpmRelease`, `server.discoverSourceControl` and `server.updateServer`

The first two were recorded on Windows with only fake command-line tools (and `System32`) on the
server's `PATH`, an empty home and no tokens in its environment, so nothing reached a network.
`tools.json` describes the tools: `argument` is the position of the argument a tool answers by. For
discovery it holds one set of tools per case; wait 30 seconds after changing them, since the server
keeps what it resolved that long. The server's folder is redacted to `<cwd>`.

`server.updateServer` holds the refusals of all three update methods from a plain `web` server.
Never record them on one that a service launcher or the desktop app started: that would update it.

## `agentSessions.import`

Recorded with `enableAgentHistoryImport` on and one session of the project in a throwaway home.

## `agentSessions.scan`

`cases.json` describes a made-up home: transcripts of Claude Code, Codex and Pi, and the checkouts
they ran in. `node apps/server/scripts/rust-agent-sessions-golden.ts <this folder>` builds it in a
temporary folder, points the process's own home there, and records what Node's scanner answers to a
scan and to the import of each project, before and after the sessions were imported. It refuses to
record when an answer names a path outside that folder. No session in it is real.

## `provider.chatgpt.reconnect-profile`

Recorded on a throwaway home with two managed Codex instances, `empty` with nothing saved and
`work` with a made-up connection written into the home's secret store, and with the network denied
as above. No value in it is real.

## `server.keybindings`

`record.mjs` runs `server.upsertKeybinding` and `server.removeKeybinding`, each on the
`keybindings.json` of its case, and keeps the answer with the file it left. The path of the file is
replaced by `<config>`.

## `git.preparePullRequestThread`

`repos.sh <empty folder>` builds what the cases run over: bare repositories for a GitLab project and
a fork, checkouts of it, and a fake `glab` and `ssh` in `bin/` that answer from them. Record with
`bin/` first on the server's `PATH`, a temporary `HOME` and the network denied as above. Replace the
folder with `<root>`, the server's base folder with `<base>` and the hash that ends a worktree's
folder name with `<hash>`. `git_prepare_pull_request_golden_tests.rs` runs the same script and
replays the cases.

## `server.getDatabaseStorage` and `server.reclaimDatabaseSpace`

The status stream never ends, so each recording stops at its first status. `*.byHand` ran a server
started by hand. The others ran one started as the desktop app does (`--bootstrap-fd`), which can
restart itself; for `status.noAutomaticShrinking` and `reclaim.accepted` its stopped database was
first rewritten with `PRAGMA auto_vacuum = 0; VACUUM`.

## `server.prepareTriage`

Recorded in this order on one server, with a Git configuration whose `url.<folder>.insteadOf` turns
the source repository into a local one with a single commit, so nothing is cloned from the network.
The release tag was added before the last case. `context` is the `context.md` the case wrote, and
`playbook` its `triage-playbook.md` up to the text of `.github/triage/PLAYBOOK.md`. Paths use
`/`, and the time, process id, OS and Node version are masked.

## `agentProfiles.subscribe`

One sequence over an empty throwaway home: `files` go into its `userdata/agent-profiles` before the
subscription, `during` after the first snapshot, and `null` removes a file. A case with
`"visible": false` ran in a session with `orchestration:read` alone. The folder is `<directory>`.

## `git.runStackedAction`

`repos.sh <empty folder>` builds the local repositories the cases run over, none with a remote.
Replace the folder with `<root>`. Recorded on Windows, where Node's file watcher tells of a hook only
after Git printed, so the replay compares hook starts and ends apart from the other events.

`publish/` holds the pushes and pull requests, each repository with a bare one beside it as its remote.
`node publish/record.mjs <checkout with packages> <empty folder> <port>` starts a server of its own on
the empty folder, where fake `glab` and `ssh` stand for the host and a fake `codex` writes the text of
every merge request. The cases run in order: some repeat an action that failed halfway.

`messages/` holds what a model writes, feature branches, and commits where something is staged or a
merge, cherry-pick or revert is under way. The same script records it with `../messages` as a fourth
argument. `left` is what `state.sh` prints of the repository after the case, and `prompts.ndjson` is
what the model was asked.

## `provider.auth`

Node's answers to `provider.auth.*` and `server.logoutAcpRegistry` over the fake agent `agent.cjs`, each
with the state `provider.auth.subscribe` settles on. `node record.mjs <checkout with packages> <empty
folder> <port>` starts a server of its own on the empty folder, with that as its home, and runs the
requests of `cases.json` in order. Flow ids, expiry times and terminal output are replaced.

## `server.acpRegistryManagement`

The cases of listing, setting and disabling the providers of an ACP agent, and of listing, importing
and deleting its sessions. `node record.mjs <checkout with packages> <empty folder> <port>` starts a
server on that folder, with the folder as its home, and runs `agent.cjs` as every agent. Import stays
with Node: `imported.sql` holds the rows it wrote, which `acp_registry_management_tests.rs` adds where
the import stood in the sequence.

## `peerLinks`

`peerLinks/node.ndjson` is one sequence: each case finds what the ones before it left. Two throwaway
servers were running, this one on port 4971 and the one it links to on 4972. Ports 4973 to 4976
held a page that is not Ortres, a forward to 4972, a socket that never answers and a self-signed
certificate; nothing listened on 4979. The `box.*` cases talk to a scripted environment on 4977,
whose fault is the last part of the case's name.

Between cases the linked environment turned Linked environments off (`list.offThere` to
`link.offThere`) and was stopped (`list.down` on), this one's setting was off for the `*.disabled`
cases, and the link's expiry was moved in its database for `*.expired`. The link cards
`answerRequest` answers were inserted as rows. `subscribeThread.snapshot` keeps only the first item.

Environment ids, the host name, folders, pairing codes and credentials are replaced. Times of the
recording day and 30 days on are masked when compared.

## `preview`

One sequence over the methods of the preview sessions, recorded on a server that has just started,
with the events `subscribePreviewEvents` sent meanwhile as the last line. `record.mjs <url>
<token file>` writes `node.ndjson` with the replies as they are on the wire. No case opens a tab with
`"runtime": "server"`, which would start a browser. Times, the server's id and the tab ids are masked
when compared.

## `checkpoint_capture`

Not an RPC method: what Node's `CheckpointService` and `CheckpointCaptureService` ask of Git, commit
and read back over a run's life. `record.mts` runs both on an in-memory database over a scripted
`CheckpointStore`, so no Git repository is involved, and writes `node.jsonl`. Every id and time in
it is made up; the random ids of the committed events are left out.

## `idle_compaction`

Not an RPC method: when Node's `idleCompactionWindow` lets an idle thread compact, and the mode that
`resolveIdleCompaction` gives an instance. `record.mts` writes made-up records and settings with the
answers to `node.jsonl`.

## `pull_request_watch`

Not an RPC method: what Node's `evaluatePullRequestWatch` reports for a read of a watched pull
request, and the wakes that `pullRequestWatch.ts` writes, which a model reads. `record.mts` runs the
cases of `pullRequestWatch.test.ts` with a recorder in between, and then made-up watches over reads
that change at random from a fixed seed.

## `composer_context`

Not an RPC method: what `projectComposerContextForProvider` and `expandAssistantCitationsForProvider`
make of a message, which a model reads. `record.mts` runs the cases of
`composerContextReferences.test.ts` and `assistantCitations.test.ts` with a recorder in between, then
made-up messages and records from a fixed seed, and citation links at the edges of what is read.

## `limit_recovery`

Not an RPC method: what `getLimitRecoveryCandidates` and `getLimitRecoveryWakeAt` of Node's
`ProjectionStore` answer after each change of the rows they read. `record.mts` changes an in-memory
database with the SQL statements it writes to `node.jsonl`, so the Rust test runs the same ones.

## `mcp_endpoint`

`node.json` holds what Node's `/mcp` answered in the scenario flow `mcp-endpoint`, whole but for
the masked ids, folders, addresses and name of this machine. `mcp::http_server::tests` sends the
same requests. The answer to `tools/list` is left out, since the catalog
(`rust/schema/mcp-tools.json`) holds every tool as Node lists it; its names stay. Record it again
with:

```sh
node rust/tools/scenarios/run.mjs --backend node --flows mcp-endpoint --out "$tmp/out.json"
jq '[.results.node[0].steps[] | select(.step != "tools.list.agent")]' "$tmp/out.json" \
  > rust/fixtures/golden/mcp_endpoint/node.json
```

## `connect`

`node.json` holds what Node answers the relay (health and credentials) and the client that links and
unlinks this environment, and which secrets each step wrote. No relay is asked: the keys are made
from fixed bytes, the clock stands still, and `{{name}}` stands for what differs in every run.
`cloud::connect_credentials::tests` repeats the steps under `/api/t3-connect`, and
`cloud::link_state::tests` those under `/api/connect`. The `route.*` steps are answered before
Connect is asked, so they are for the routes. `clientSteps` holds what each route under
`/api/connect` answers per scope, over real sign-in, to a readable and an unreadable payload;
`auth::environment_auth::http_routes::tests` repeats it. Record it again from `apps/server` with:

```sh
node scripts/rust-connect-golden.ts ../../rust/fixtures/golden/connect/node.json
```

`relay.json` holds the other direction: each request that Node sends to a made-up relay for
a link, its recovery and its release, with the answers it was given, the secrets it left
and what a check of the tunnel's reachability says. `cloud::cloud_link::tests` and
`cloud::connect_reachability::tests` repeat it, but for the two cases that set `unwritable`.
Record it again from `apps/server` with:

```sh
node scripts/rust-connect-relay-golden.ts ../../rust/fixtures/golden/connect/relay.json
```

## `link_threads`

`node.json` holds what Node answers a linked environment that reads a thread here
(`/api/links/thread/*`), over real sign-in and threads told apart by their ids. `items` is what a
subscriber of `thread:box` gets. `peer::link_thread_http::tests` repeats the steps. Record it again
from `apps/server` with:

```sh
node scripts/rust-link-threads-golden.ts ../../rust/fixtures/golden/link_threads/node.json
```

## `migrations.rows`

`node.json` holds steps for made-up rows and what Node's migrations make of them: rows for each
migration that changes data, inserted at the head before it, more rows than a page for those that
read in pages, and two rows in every table from the first V2 head on, with the rows and the schema
after each later migration. A digest stands for what is large or repeats; the full rows follow each
changed step. `golden_rows_tests` in ortres-store repeats the steps. Record it again from
`apps/server` with:

```sh
node scripts/rust-migration-rows-golden.ts ../../rust/fixtures/golden/migrations.rows/node.json
```

## `without_node`, `web_app` and `server_options`

What ortresd does itself with `--without-node`, compared with Node. `without_node/node.json` holds
what Node makes of the E2EE identity seed for each kind of file it finds, and the settings that stay
in a new database file; the recorder stops when that database's schema is not the one in
`migrations.schema/head.json`. `web_app/node.json` holds the files of a made-up web app and what
Node's static route, with its CORS and compression, answers for them to requests written by hand to
the socket. `server_options/node.json` holds what `resolveServerConfig` makes of flags, variables
and the desktop app's envelope; `null` is a refusal, and a `null` port one that Node picks itself.
`without_node`'s tests in ortresd repeat all three. Record them again from `apps/server` with:

```sh
node scripts/rust-without-node-golden.ts ../../rust/fixtures/golden/without_node/node.json
node scripts/rust-web-app-golden.ts ../../rust/fixtures/golden/web_app/node.json
node scripts/rust-server-options-golden.ts ../../rust/fixtures/golden/server_options/node.json
```

## `settings_owner` and `keybindings_owner`

`node.json` holds what `ServerSettingsService` makes of made-up settings files, secrets and rows:
the settings after each step (only what differs from the defaults), what it tells its subscribers,
the file and the secrets it leaves, the order of its writes, and its answers to ortresd's requests.
Where `restarted` is there, it is what a new server makes of the home as it was before each write.
`without_node::settings::tests` in ortresd repeats the steps. `keybindings_owner/node.json` holds the
same for the `Keybindings` service, with each default as its place in the list; `keybindings::tests`
beside it repeats those. Record them again from `apps/server` with:

```sh
node scripts/rust-settings-golden.ts ../../rust/fixtures/golden/settings_owner/node.json
node scripts/rust-keybindings-golden.ts ../../rust/fixtures/golden/keybindings_owner/node.json
```

## `provider_answers`

`node.json` holds what Node answers ortresd about made-up providers: each kind of refresh with the
calls it makes of the registry, the config feed of each kind of client after each change, and what
`spawnAndCollect` makes of small programs in a temporary folder. A probe holds its program for
`/bin/sh` and for `cmd.exe`; the fixture was recorded on Windows, where an argument is printed with
its quotes. `without_node::provider_answers::tests` and `without_node::probe_commands::tests` in
ortresd repeat them. Record it again from `apps/server` with:

```sh
node scripts/rust-provider-answers-golden.ts ../../rust/fixtures/golden/provider_answers/node.json
```

## `turn_answers`

`node.json` holds whether Node's gateway can carry what a provider instance needs from made-up model
servers, and the local models that a usage summary leaves out of the spend.
`without_node::turn_answers::tests` and `without_node::upkeep_answers::tests` in ortresd repeat them.
Record it again from `apps/server` with:

```sh
node scripts/rust-turn-answers-golden.ts ../../rust/fixtures/golden/turn_answers/node.json
```

## `claude_history`

`node.json` holds what the Agent SDK of the installed version resolves from made-up settings files of
Claude Code, which messages it reads from made-up sessions and subagents, and the files it writes when
it forks a session, in a temporary `CLAUDE_CONFIG_DIR`. New ids and times are replaced by names. The
managed settings of the machine that records would show in it, so record on one without them.
`claude_adapter_v2::local_history::tests` in ortresd repeats the cases. Record it again after an
update of the SDK, from `apps/server`, with:

```sh
node scripts/rust-claude-history-golden.ts ../../rust/fixtures/golden/claude_history/node.json
```

## `socket_e2ee`

`node.json` holds what the real client and server of `packages/shared/src/socketE2ee.ts` write to
each other with fixed keys and randomness, and how the server ends a socket for every kind of frame
it refuses. The keys in it are made up. `socket_e2ee::client_socket::tests` in ortresd gives the
same frames to its own server side. Record it again from `packages/shared` with:

```sh
node scripts/rust-socket-e2ee-golden.ts ../../rust/fixtures/golden/socket_e2ee/node.json
```

## `socket_route`

`node.json` holds how a throwaway Node server answers upgrades of `/ws`, what it says to messages
that no method answers, when it sends its heartbeat, whom it counts as connected and how it ends
sockets. `<ticket>` and the like stand for a credential. `socket::direct::tests` in ortresd repeats
it on the route it serves without Node. Record it again from the repository root with:

```sh
node rust/fixtures/golden/socket_route/record.mjs
```

## `sign_in_without_node`

What Node's server leaves around sign-in when it starts: the hosted apps that it names for each
`ORTRES_HOSTED_APP_URL`, and for each host the record in `server-runtime.json` and the address of
the pairing link. `without_node::sign_in::tests` and `cloud::public_config::tests` in ortresd repeat
them. Record it again from `apps/server` with:

```sh
node scripts/rust-sign-in-without-node-golden.ts ../../rust/fixtures/golden/sign_in_without_node/node.json
```

## `thread_credentials`

`node.json` holds what Node answers ortresd about the credentials of its agents, one step after
another: what it issues, resolves, lets expire and revokes, whom `/mcp` names for a request, and how
it refuses one. `{{name}}` stands for a token or a session id. `without_node::thread_credentials` in
ortresd repeats the steps. Record it again from `apps/server` with:

```sh
node scripts/rust-thread-credentials-golden.ts ../../rust/fixtures/golden/thread_credentials/node.json
```

## `inference_gateway`

`node.json` holds what Node's `/inference` answers and asks of a made-up local server, one request after
another, with the rows it writes and the replies it stopped. `{{upstream}}` and `{{closed}}` stand for
the server's address and one where nobody listens, and `{{name}}` in a header for the credential
of that name. `timed` holds replies over a clock that only moves when told, with exact times.
`inference::inference_gateway` in ortresd builds the same world and repeats both. Record it again from
`apps/server` with:

```sh
node scripts/rust-inference-gateway-golden.ts ../../rust/fixtures/golden/inference_gateway/node.json
```

## `crash_recovery`

`sequences.jsonl` holds what Node's `ProviderRuntimeRecoveryService` does with the threads of a server
that crashed or quit, in the format of `orchestrator` and with its harness: made-up threads in a
database in memory, and the whole database after each step. The world tests of the orchestrator in
`ortres-orchestration` repeat the steps. In the lot `several` they ignore the order of events, because
Rust stops the sessions of a pass after all its threads. Record it again, or check it with `--check`,
from the root with:

```sh
node rust/fixtures/golden/crash_recovery/record.mts
```

## `thread_dispatch`

`node.json` holds what Node answers `orchestrationDispatch` about projects and threads, with a made-up
thread in a database in memory. A step without an `answer` died. `without_node::thread_dispatch` in
ortresd repeats the steps. Record it again, or check it with `--check`, from the root with:

```sh
node rust/fixtures/golden/thread_dispatch/record.mts
```

## `event_pruning`

`node.json` holds which rows Node's database maintenance deletes: made-up events, receipts and marks,
and what is left after one pass, or after the repair that rewrites the file. `<25h>` in a statement
stands for the time 25 hours before the run. `without_node::database_repair` in ortresd repeats the
cases. Record it again from `apps/server` with:

```sh
node scripts/rust-event-pruning-golden.ts ../../rust/fixtures/golden/event_pruning/node.json
```

## `server_answers`

`node.json` holds what Node answers ortresd about choosing a theme, one choice after another with the
files and settings each leaves, and what its `authAccess` feed tells of made-up changes.
`without_node::server_answers` and `without_node::access_feed` in ortresd repeat them. Record it again
from `apps/server` with:

```sh
node scripts/rust-server-answers-golden.ts ../../rust/fixtures/golden/server_answers/node.json
```

## `git_without_node`

`node.json` holds what Node's Git services answer ortresd in temporary repositories: status fetches
and pulls, pull requests from a made-up host, write leases, worktree plans and busy checkouts. `$`
stands for the temporary folder, and `setup` makes the repositories before each case.
`git_without_node::tests` in ortresd repeats the steps on its own answers. Record it again, which
takes about a minute and a half, from `apps/server` with:

```sh
node scripts/rust-git-without-node-golden.ts ../../rust/fixtures/golden/git_without_node/node.json
```

## `forge_without_node`

`node.json` holds what Node answers ortresd about pull requests (epochs, and who is told of a merge
or a changed state), the sign-in of the GitHub app over a made-up GitHub, and the environment of a
provider's terminal, where `$` stands for the home folder. `forge_without_node::tests` and
`terminal_without_node::tests` in ortresd repeat them on their own answers. Record it again from
`apps/server` with:

```sh
node scripts/rust-forge-without-node-golden.ts ../../rust/fixtures/golden/forge_without_node/node.json
```

## `texts_without_node`

`node.json` holds what Node asks a made-up model for commit messages, pull requests and review
guides, what it makes of the replies, and how it chooses the model and the rules of the text. `setup`
lists the files and Git commands that make its repositories, and `$` stands for the folder they are
in. `texts_without_node::tests` in ortresd repeats them. Record it again from `apps/server` with:

```sh
node scripts/rust-texts-without-node-golden.ts ../../rust/fixtures/golden/texts_without_node/node.json
```

## `work_without_node`

`node.json` holds which saves of a team's workflow Node refuses, the origin of the webhook URLs, the
projects of clones over the real project service, and what the scheduled tasks do over restarts, two
servers on one database and a changed clock. The recorder makes the threads and the time.
In `unreadable.next` Node saves a text that is no team document over a team at work; ortresd without
Node refuses that one on purpose.
`without_node::work_*::tests` and `scheduled_task_service::tests::without_node` in ortresd repeat
them. Record it again from `apps/server` with:

```sh
node scripts/rust-work-without-node-golden.ts ../../rust/fixtures/golden/work_without_node/node.json
```

## `acp_without_node`

`node.json` holds what Node's catalog of the ACP Registry makes of made-up agents, step by step over
one home, and how it refuses to manage an instance. `serve` is the index that the registry has from
then on. `{{home}}`, `{{target}}` and the like stand for what differs between machines.
`without_node::acp_registry_catalog::tests` and `without_node::acp_registry_answers::tests` in
ortresd repeat them. Record it again from `apps/server` with:

```sh
node scripts/rust-acp-without-node-golden.ts ../../rust/fixtures/golden/acp_without_node/node.json
```

## `webhook_route`

`node.json` holds what Node's webhook route answers over HTTP, with what each request started and
stored: paths, sizes, signatures, repeats, the rate limit and the proofs of the relay, which made-up
keys sign. The recorder makes the threads and the time.
`scheduled_task_service::tests::webhook_route` in ortresd repeats the requests. Record it again from
`apps/server` with:

```sh
node scripts/rust-webhook-route-golden.ts ../../rust/fixtures/golden/webhook_route/node.json
```

## `mcp_oauth`

`node.json` holds what Node's sign-in for MCP clients answers, with whom `/mcp` then names and the
client pairing of a peer link. The steps go in order, as each may use what an earlier one gave out:
`{{name}}` stands for a credential, id or time that differs in every run. Client ids are signed with
a fixed key, so ortresd must sign the same ones.
`auth::environment_auth::http_routes::mcp::tests` repeats the steps. Record it again from
`apps/server` with:

```sh
node scripts/rust-mcp-oauth-golden.ts ../../rust/fixtures/golden/mcp_oauth/node.json
```

## `mcp_protocol`

`node.json` holds what Node's `/mcp` answered in the scenario flow `mcp-protocol`, masked as above.
`mcp::http_server::tests` sends the same requests. Record it as `mcp_endpoint`, with the flow
`mcp-protocol` and without the `jq` filter for `tools.list.agent`.

## `command_line`

`node.json` holds what the real `t3` commands print, each run in a temporary home: `parsed` the help
and what Node says of command lines it refuses, `steps` the `auth` and `project` commands one after
the other without a server, `connectDevices` the list of made-up Ortres Connect devices, `pair` with
a made-up server that only says what it is, and `triage` where no agent is installed. `$` stands for
the folder, `<id>`, `<time>`, `<token>`, `<client>`, `<serial>`, `<sha256>` and `<sans>` for what
differs from run to run or names the machine. The status is not recorded, as it shows the service of
the machine.
`command_line` in ortresd repeats them. Recording takes about two minutes, from `apps/server` with:

```sh
node scripts/rust-command-line-golden.ts ../../rust/fixtures/golden/command_line/node.json
```

`install.json` and `update.json` hold the help and the refusals of those commands. `ssh-helper.json` holds what
`t3 __ssh-helper` prints and exits with for made-up runtime files, where `<self>` stands for the id
of the process that records or tests:

```sh
node scripts/rust-command-line-install-golden.ts ../../rust/fixtures/golden/command_line/install.json
node scripts/rust-command-line-ssh-helper-golden.ts ../../rust/fixtures/golden/command_line/ssh-helper.json
node scripts/rust-command-line-update-golden.ts ../../rust/fixtures/golden/command_line/update.json
```

`connect.json` holds the same for `t3 up` and `t3 connect`: `rootHelp` is `t3 --help`, `steps` are commands
that ask nobody, each list in a home whose secret store first gets `secrets`, and `signedInPage` is
what the browser shows after a sign-in. The relay and the sign-in service in it are made up:

```sh
node scripts/rust-command-line-connect-golden.ts ../../rust/fixtures/golden/command_line/connect.json
```

`environment.json` and `theme.json` hold the help and refusals of those commands, and in `flows` what
they print one after the other in a home, after `files` are written and the machines in `stop` are
stopped. `{one}` and the like are the addresses of the made-up environments in `machines`, all on
this machine. `left` is the settings and theme files after a step. Node's log lines are left out:

```sh
node scripts/rust-command-line-environment-golden.ts ../../rust/fixtures/golden/command_line/environment.json
node scripts/rust-command-line-theme-golden.ts ../../rust/fixtures/golden/command_line/theme.json
```

`thread.json` holds what `t3 thread` prints and asks of a made-up MCP server that gives a tool the
next of its `answers` with each call. `$` at the start of a text there is the folder. `waits` are the
cases with `--wait`, `wire` is every request of the first case, and `none`, `dead` and `closed` are
without a server, with the record of one that ended, and with one that does not answer. Recording
takes about six minutes, as a wait lasts for real.

`doctor.json` holds what `t3 doctor` prints for the databases that a case makes: `current` runs on
an empty one, or with `isWhole` on that of a server, and `legacy` on the one from before 0.1.0.
`left` is what is there afterwards. `<size>` stands for sizes that differ with the version of SQLite:

```sh
node scripts/rust-command-line-thread-golden.ts ../../rust/fixtures/golden/command_line/thread.json
node scripts/rust-command-line-doctor-golden.ts ../../rust/fixtures/golden/command_line/doctor.json
```

`policy.json` holds what the `t3 policy` commands print for the policy file or the record of a server
that a case has, and in `made` the templates they write. Record it on a machine without a managed
policy. `uninstall.json` holds the paths that `t3 uninstall --all` looks for, taken from the function
that lists them: the command itself is never run, as it would remove the app of whoever records it.

```sh
node scripts/rust-command-line-policy-golden.ts ../../rust/fixtures/golden/command_line/policy.json
node scripts/rust-command-line-uninstall-golden.ts ../../rust/fixtures/golden/command_line/uninstall.json
```

## `acp-mcp-commands`

`node.json` holds what the real `acp-mcp-bridge` and `acp-mcp-call` commands print and ask of a local
MCP server that answers as `cases.json` says. `mcp::acp_commands::tests` in ortresd repeats them.
Record it again from `apps/server` with:

```sh
node scripts/rust-acp-mcp-commands-golden.ts
```

## `noname-agent`

`node.json` holds the lines that the real `noname-acp` agent writes for the steps in `cases.json`, and
what it asks of a local server, without the ids of Node's own spans.
`without_node::no_name_agent::tests` in ortresd repeats them. Record it again from `apps/server` with:

```sh
node scripts/rust-noname-agent-golden.ts
```

## `agent-device-launcher`

`node.json` holds which commands the launcher of agent-device starts and refuses. The recorder takes
the launcher's source from `device/agent_device_shim.rs`, its only copy, and runs it in Node with a
made-up program. `$open` and `$closed` stand for ports of this machine.
`device::agent_device_launcher::tests` in ortresd asks the launcher that needs no script file. Record
it again from `apps/server` with:

```sh
node scripts/rust-agent-device-launcher-golden.ts
```

## `document_text`

`node.json` holds the text that the real worker of `DocumentText.ts` extracts from made-up notebooks,
null where it rejects one. Notebooks that reach a limit are recorded by their length, start and end.
`provider::document_text::notebook::tests` in ortresd repeats them. Record it again from
`apps/server` with:

```sh
node scripts/rust-document-text-golden.ts ../../rust/fixtures/golden/document_text/node.json
```

`files.json` holds documents of the other formats beside their texts: the cases of
`userInputAttachments.test.ts`, and more for what the XML and the RTF reader accept. The `mix` cases
are random. `[content, count]` within a list repeats a content. A long text is recorded by its
length, its hash, its start and its end. `provider::document_text::office::tests` repeats them. Add
a case without a `text`, then record all of them again from `apps/server` with:

```sh
node scripts/rust-document-files-golden.ts ../../rust/fixtures/golden/document_text/files.json
vp fmt ../../rust/fixtures/golden/document_text/files.json
```

`rust-document-text-tables.ts` writes the code pages and the XHTML entities that ortresd reads RTF
and EPUB with:

```sh
node scripts/rust-document-text-tables.ts ../../rust/crates/ortresd/src/provider/document_text
```

## `pull_request_hosts`

`pull_request_hosts/<kind>.json` holds what a forge's real pull request provider answers over a
made-up host, with every command it ran and every request it sent. From `apps/server`, for each kind:

```sh
node scripts/rust-pull-request-host-golden.ts gitlab ../../rust/fixtures/golden/pull_request_hosts/gitlab.json
```

A further forge is a file in `apps/server/scripts/rust-pull-request-hosts/`, an adapter registered in
`forge_adapters.rs`, and its kind in `RECORDED` of `forge_adapters_tests.rs`.

## `cursor_usage`

`node.json` holds what the real reader of Cursor account usage (`accountUsage.ts`) makes of made-up
accounts that a fake HTTP client answers for: the first and last records, a digest of all of them,
and the requests of a read that succeeded. `server_account_usage_tests.rs` in ortres-provider
answers the same over a local server. No request leaves the machine. From `apps/server`:

```sh
node scripts/rust-cursor-usage-golden.ts
```
