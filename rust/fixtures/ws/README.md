# Recorded WebSocket fixtures

Real local-server traffic, captured through `scripts/ws-record-proxy.ts` (client
`?frameParts=1`) and redacted with `scripts/redact-fixtures.ts`.

`1.ndjson` is a browser session on a fresh data dir with the `Replay (dev)`
provider: the project list, the Ortres project, an existing thread (scrolled, then
one more turn sent), the Files panel with two folders expanded, Settings → General
and Settings → Providers. The web app reads settings through
`subscribeServerConfig`, so it sends no `server.getSettings`.

`2.ndjson` is a scripted client: `server.getSettings` and a `projects.listEntries`
reply split into U+001E parts, which the tool joins before redacting.

Home paths, the machine name, the GitHub login, name and avatar id (`--redact`),
tokens, UUIDs and timestamps are replaced; `t` is 0.
