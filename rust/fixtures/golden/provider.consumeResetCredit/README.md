# provider.consumeResetCredit goldens

Only for usage limit sources (`sourceId`): a provider instance's credits stay with Node. Every key,
account and credit in here is made up, and no provider is called.

- `hub.json`: the settings Node starts with, and all the fake hub answers.
- `fake-hub.mjs`: that hub. The Rust test
  (`rust/crates/ortresd/src/usage/usage_limit_sources_host/host_tests.rs`) answers from `hub.json`
  too.
- `node.ndjson`: the snapshots Node read, then one case per line with Node's `exit`. Times of
  reading are replaced.

## Recording

With `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA` and `CODEX_HOME` pointed into the temporary
directory:

```sh
node -p 'JSON.stringify(require("./rust/fixtures/golden/provider.consumeResetCredit/hub.json").settings)' \
  > "$tmp/base/userdata/settings.json"
node rust/fixtures/golden/provider.consumeResetCredit/fake-hub.mjs &
node rust/tools/scenarios/closed-server.mjs --base-dir "$tmp/base" --port 38990 --no-browser &
node rust/tools/scenarios/closed-server.mjs auth session issue --base-dir "$tmp/base" --token-only > "$tmp/token"
node rust/fixtures/golden/provider.consumeResetCredit/record.mjs --url http://127.0.0.1:38990 \
  --token-file "$tmp/token" --out node.ndjson
```

Then stop the hub and that server (their PIDs only). Two recordings give the same bytes.
