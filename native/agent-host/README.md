# m3-agent-host

Native multi-session ACP agent for M3 Code (#491). One process serves many ACP
sessions over a single stdio connection: every session is a tokio task, not an
OS process. It is the path to 1000 threads in 16 GB, which no external agent
CLI fits (Kilo ~1 GB per session, Cline ~300 MB).

The server launches it through the `m3-native` source of the ACP registry
provider (`packages/provider-acp-registry`). The binary is resolved like
`t3-resource-monitor`: `settings.commandPath`, then `M3_AGENT_HOST_PATH`, then
`resources/agent-host/` in the packaged app, then local Cargo output.

## What it does

- **ACP, agent side** (`agent-client-protocol` 5.x, protocol v1): `initialize`,
  many `session/new`, `session/load` (replays history, then resumes),
  `session/prompt`, `session/cancel`. `initialize` advertises `loadSession`,
  HTTP MCP, and `_meta.m3.multiSession = true`.
- **Per-session MCP servers** over streamable HTTP through the `rmcp` client. An
  `Authorization: Bearer …` header becomes the rmcp auth header; other headers
  are passed through. Tools appear to the model as `mcp__<server>__<tool>`.
  stdio and SSE MCP servers are reported as unsupported.
- **LLMs**: OpenAI-compatible streaming chat completions with tool calls
  (OpenAI, tokenrouter, OpenRouter, Kilo Gateway, …) and Anthropic Messages.
  All sessions share one `reqwest` client (HTTP/2 when the server offers it,
  rustls with the `ring` provider, so cross builds need no cmake/NASM).
- **Runtime**: per-session history and cwd, compaction past a token estimate
  (older turns are summarized by the model; the cut never splits a tool call
  from its result), history persisted in SQLite (WAL, one shared connection).
- **Tools**: `read`, `write`, `edit`, `list`, `glob` (globset + ignore), `grep`
  (`ignore` + `grep-searcher`/`grep-regex`), `shell`.
- **Shell governor**: a global semaphore (default 10 concurrent commands); each
  command tree runs in a Windows Job Object with `JOB_OBJECT_LIMIT_JOB_MEMORY`
  and `KILL_ON_JOB_CLOSE`, killed with `TerminateJobObject` on timeout or
  cancel. On Unix the child gets its own process group and `RLIMIT_AS`, and the
  group is `SIGKILL`ed (best effort; cgroups need a delegated hierarchy).
- **Delta coalescing**: text deltas are released at most once per 50 ms per
  session, so 1000 streams do not flood the pipe.

## Configuration

Environment (the server forwards the provider instance's environment):

| Variable                      | Default                                                                     |
| ----------------------------- | --------------------------------------------------------------------------- |
| `M3_AGENT_PROVIDER`           | `openai` (`anthropic` if only `ANTHROPIC_API_KEY` is set)                   |
| `M3_AGENT_BASE_URL`           | `https://api.openai.com/v1` / `https://api.anthropic.com`                   |
| `M3_AGENT_MODEL`              | `gpt-5` / `claude-sonnet-5-5`                                               |
| `M3_AGENT_API_KEY`            | falls back to `OPENAI_API_KEY`, `OPENROUTER_API_KEY` or `ANTHROPIC_API_KEY` |
| `M3_AGENT_DB`                 | `~/.m3/agent-host/sessions.sqlite` (`:memory:` for none)                    |
| `M3_AGENT_SHELL_CONCURRENCY`  | `10`                                                                        |
| `M3_AGENT_SHELL_MEMORY_MB`    | `1536`                                                                      |
| `M3_AGENT_SHELL_TIMEOUT_SECS` | `120` (max 600)                                                             |
| `M3_AGENT_COMPACT_TOKENS`     | `100000`                                                                    |
| `M3_AGENT_COMPACT_KEEP`       | `6` messages                                                                |
| `M3_AGENT_COALESCE_MS`        | `50` (never lower)                                                          |
| `M3_AGENT_MAX_TURNS`          | `50`                                                                        |

`--config <file.json>` overrides the environment (`llm`, `dbPath`,
`shellConcurrency`, `shellMemoryLimitMb`, …). A session can override the model
with `_meta.m3.llm` (`provider`, `baseUrl`, `model`, `apiKey`, `maxTokens`) on
`session/new` or `session/load`. Keys are never logged: `Debug` redacts them
and provider errors are scrubbed before they reach stderr or the client.

## Tests

```sh
cargo test --manifest-path native/agent-host/Cargo.toml
cargo test --manifest-path native/agent-host/Cargo.toml --test load -- --nocapture
```

`tests/acp.rs` drives the real binary over stdio against a fake OpenAI SSE
server and a fake streamable-HTTP MCP server. `tests/load.rs` opens 1000
sessions, streams all of them at once (40 deltas over ~1 s each), and asserts
peak RSS ≤ 3 GB and idle cost ≤ 3 MB per session. `M3_LOAD_SESSIONS` changes
the count.

Measured on an i5-12500H, Windows 10, debug build (2026-12-08):

| Metric                                           | Value      |
| ------------------------------------------------ | ---------- |
| RSS, 1 warm session                              | 15 MB      |
| RSS, 1000 idle sessions                          | 23 MB      |
| Idle cost per session                            | ~8 KB      |
| `session/new` × 1000                             | 160 ms     |
| Peak RSS, 1000 sessions streaming at once        | 118–124 MB |
| Concurrent LLM streams at peak                   | 1000       |
| `session/update` notifications for 40 000 deltas | ~26 000    |

## Not implemented yet

- `session/request_permission`: tools run without asking; the shell governor is
  the guard.
- Images and audio in prompts (text and embedded text resources only).
- stdio/SSE MCP servers, terminals through the client, modes and config options.
