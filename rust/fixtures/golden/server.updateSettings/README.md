# server.updateSettings goldens

Every secret in here is made up and starts with `fake-` (or is an `op://Fake/...` reference). No
real `settings.json` or secret store was read.

`node.ndjson` holds one case per line: `settings.json` and the settings' secrets before the
request, the payload, Node's raw `exit`, and the file and the secrets after it. `scopes` is there
where the token had only those, `forwarded` where ortresd leaves the change to Node (it does not
answer for such settings), and `client` is what the connection said it can decode. The cases
are in `record.mjs`.

## Recording

Run Node with no sidecar and with `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA` and
`CODEX_HOME` pointed into the temporary directory, so no real home file is read:

```sh
echo '{"projectSettingsFolded":true}' > "$tmp/base/userdata/settings.json"
node apps/server/src/bin.ts --base-dir "$tmp/base" --port 38987 --no-browser &
issue() { node apps/server/src/bin.ts auth session issue --base-dir "$tmp/base" --token-only "$@"; }
issue --scope settings:write --scope providers:manage --scope access:write \
  --scope orchestration:operate --scope orchestration:read > "$tmp/token"
export SCOPED_TOKENS='{"settings:write":"...","providers:manage":"...","settings:write providers:manage":"..."}'
node rust/fixtures/golden/server.updateSettings/record.mjs --url http://127.0.0.1:38987 \
  --state-dir "$tmp/base/userdata" --token-file "$tmp/token" --out node.ndjson
```

Then stop that server (its PID only). Start recording once it is done starting: its startup
sweep removes the overrides of projects it does not know. Two recordings give the same bytes.
