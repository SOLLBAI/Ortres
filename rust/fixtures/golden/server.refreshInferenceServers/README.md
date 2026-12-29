# server.refreshInferenceServers and server.checkInferenceModelImages goldens

Every server, key and password in here is made up.

- `server.json`: the settings Node starts with, and what the one fake model server answers. A path
  under `/v1/` needs `key`; `record.mjs` answers the chat requests itself, and the Rust test
  (`rust/crates/ortresd/src/inference/inference_host/host_tests.rs`) answers them the same way.
- `node.ndjson`: one case per line, in the order they were asked, with Node's `exit`. Every
  `checkedAt` that is set reads `<time>`.

## Recording

Run Node with no sidecar and with `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA` and
`CODEX_HOME` pointed into the temporary directory:

```sh
node -p 'JSON.stringify(require("./rust/fixtures/golden/server.refreshInferenceServers/server.json").settings)' \
  > "$tmp/base/userdata/settings.json"
node rust/tools/scenarios/closed-server.mjs --base-dir "$tmp/base" --port 38989 --no-browser &
node rust/tools/scenarios/closed-server.mjs auth session issue --base-dir "$tmp/base" --token-only > "$tmp/token"
node rust/fixtures/golden/server.refreshInferenceServers/record.mjs --url http://127.0.0.1:38989 \
  --token-file "$tmp/token" --out node.ndjson
```

Then stop that server (its PID only). Two recordings give the same bytes. Ports 18772 and 18773
must be free.
