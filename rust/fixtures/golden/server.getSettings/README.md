# server.getSettings goldens

Every secret in these fixtures is made up and starts with `fake-` (or is a `op://Fake/...`
reference). No real `settings.json` or secret store was read.

- `fixtures/<name>/settings.json` (and `secrets/*.bin` for `secrets-stored`) is copied into
  `<base>/userdata/` of a fresh temporary base directory before Node starts.
- `fixtures/<name>/settings.after.json` is `settings.json` as Node left it after it started and
  answered (Node migrates some files on load and enables a detected provider at startup).
- `node.ndjson` holds Node's raw `server.getSettings` `Exit.value` for each fixture and each
  `SettingsClient` combination (`clientCapabilities` of `settingsSecretReferences` and
  `httpUsageLimitSources`), written by `record.mjs`.
- `expectations.json` says, per fixture, whether ortresd answers or hands back for the input
  and the after file, and whether Node rewrites the file on load.
- `driver-config-fields.json` is each driver's plain config fields as Node's schemas list them.

## Recording

Run Node with no sidecar and with `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA` and
`CODEX_HOME` pointed into the temporary directory, so no real home file is read:

```sh
node apps/server/src/bin.ts --base-dir "$tmp/base" --port 38981 --no-browser &
node apps/server/src/bin.ts auth session issue --base-dir "$tmp/base" --token-only > "$tmp/token"
node rust/fixtures/golden/server.getSettings/record.mjs --url http://127.0.0.1:38981 \
  --token-file "$tmp/token" --fixture <name> --out node.ndjson
cp "$tmp/base/userdata/settings.json" fixtures/<name>/settings.after.json
```

Then stop that server (its PID only) and repeat with a fresh directory for the next fixture.

`instance-env-secrets` covers provider `environment` variables: plain, plain with a stale
`valueRedacted`, sensitive inline, sensitive empty, sensitive stored (with and without an inline
shadow value, and with no stored file), defaults, a name with spaces around it, a `secret`
reference with spaces and an extra key, and an unknown key. Its `secrets/` folder holds the two
fake stored values and is copied to `<base>/userdata/secrets/`. The test reads each fixture's
`secrets/` folder as the secret store.
