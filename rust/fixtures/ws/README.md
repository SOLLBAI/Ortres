# Recorded WebSocket fixtures

Real local-server traffic, captured through `scripts/ws-record-proxy.ts` (client
`?frameParts=1`) and redacted with `scripts/redact-fixtures.ts`.

`1.ndjson` is a small session; `2.ndjson` has a `projects.listEntries` reply
split into U+001E parts, which the tool joins before redacting.

The requests are those the screens send: start-up config
(`subscribeServerConfig`), Settings → General (`server.getSettings`) and the
project list for a 1,200-file sample. No browser automation was available, so a
scripted client sent them.

Home paths, tokens, UUIDs and timestamps are replaced; `t` is 0.
