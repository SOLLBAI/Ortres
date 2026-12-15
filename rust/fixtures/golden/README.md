# RPC golden results

`apps/server/scripts/rust-rpc-golden.ts` calls given RPC methods on a running server and writes
one result per case, so a Rust port can be compared with Node exactly. The companion session
recordings live in `rust/fixtures/ws/`.

## Run against a throwaway server

Use a fresh temporary base directory, never `~/.t3/userdata` or `~/.ortres/userdata`.

```sh
tmp="$(mktemp -d)"
node apps/server/src/bin.ts --base-dir "$tmp" --port 38981 --no-browser
node apps/server/src/bin.ts auth session issue --base-dir "$tmp" --token-only > "$tmp/token"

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
