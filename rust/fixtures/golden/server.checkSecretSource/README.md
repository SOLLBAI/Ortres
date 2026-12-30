# server.checkSecretSource goldens

Every provider and secret in here is made up, and 1Password is never run.

- `op.json`: the settings Node starts with, and what the fake `op` answers per reference.
- `fake-op.mjs`: that `op`. The Rust test
  (`rust/crates/ortresd/src/secrets/secret_host_tests.rs`) answers from `op.json` too.
- `node.ndjson`: one case per line with Node's `exit`.

## Recording

Put a program called `op` that runs `node fake-op.mjs "$@"` in a directory of its own (on Windows an
`op.cmd` with `@node "…\fake-op.mjs" %*`), and that directory first on `PATH`. Then, with `HOME`,
`USERPROFILE`, `APPDATA`, `LOCALAPPDATA` and `CODEX_HOME` pointed into the temporary directory:

```sh
node -p 'JSON.stringify(require("./rust/fixtures/golden/server.checkSecretSource/op.json").settings)' \
  > "$tmp/base/userdata/settings.json"
node rust/tools/scenarios/closed-server.mjs --base-dir "$tmp/base" --port 38990 --no-browser &
node rust/tools/scenarios/closed-server.mjs auth session issue --base-dir "$tmp/base" --token-only > "$tmp/token"
node rust/fixtures/golden/server.checkSecretSource/record.mjs --url http://127.0.0.1:38990 \
  --token-file "$tmp/token" --out node.ndjson
```

Then stop that server (its PID only). Two recordings give the same bytes. "a readable secret" must
read `Resolved`: otherwise Node did not find the fake `op`, or refused the settings file.
