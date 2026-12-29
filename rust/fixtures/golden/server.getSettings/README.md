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
node rust/tools/scenarios/closed-server.mjs --base-dir "$tmp/base" --port 38981 --no-browser &
node rust/tools/scenarios/closed-server.mjs auth session issue --base-dir "$tmp/base" --token-only > "$tmp/token"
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

The `cloud-speech-*` fixtures cover `cloudSpeechCredentials` field secrets, which ortresd answers
per `SettingsClient`:

- `cloud-speech-secrets`: `openai` stored (`secrets/voice-cloud-openai.bin` holds a fake value),
  `xai` a `SecretReference` with spaces and an extra key (a reference for `secretReferences`
  clients, the `SECRET_REDACTED` marker for the others), `openrouter` marked stored with no file
  (`""`).
- `cloud-speech-empty-stored`: both markers point at stored files that decode to `""` (an empty
  file, and a UTF-8 BOM alone, which `TextDecoder` drops).
- `cloud-speech-inline`: an inline value, which Node moves to the store and writes back on load
  (Rust hands the input back). Its `secrets/` folder is the file Node wrote, with the same fake
  value, so the after file is answered.

The `usage-limit-sources*` fixtures cover `usageLimitSources`, which ortresd answers per
`SettingsClient` (a client without `httpUsageLimitSources` gets only the `cliproxy` sources):

- `usage-limit-sources`: `proxy` stored (`secrets/usage-limit-source-cHJveHk.bin` holds a fake
  value), with an untrimmed `url`, an unknown key and the `enabled` default; `meter` an `http`
  source with an untrimmed `label` and a `SecretReference` with spaces and an extra key;
  `quiet` an empty key; `nofile` marked stored with no file; `empty` marked stored over an empty
  file; `bare` no `managementKey`; `hidden` an `http` source marked stored over a fake value.
- `usage-limit-sources-inline`: an inline `managementKey`, which Node moves to the store and
  writes back on load (Rust hands the input back). Its `secrets/` folder is the file Node wrote,
  with the same fake value, so the after file is answered.

`SECRET_REDACTED` is six U+2022 BULLET characters, stored as UTF-8 (`e2 80 a2`). A viewer that
reads the files as Windows-1252 (Windows PowerShell 5.1's `Get-Content` without
`-Encoding UTF8`) shows each one as `â€¢`; the bytes are correct.

The `device-hosts*` fixtures cover `deviceHosts`, `easDeviceHosts` and `simlockDeviceHosts`:

- `device-hosts`: SSH hosts with and without `kind`, untrimmed fields and an unknown key; Expo
  hosts with a stored token (`secrets/device-host-ZXhwbw-YWNjZXNzVG9rZW4.bin`), a
  `SecretReference` with spaces and an extra key, a marker with no file, a marker over an empty
  file, no token and an empty token; Simlock hosts with a stored token (the same id `expo` as an
  Expo host, under its own `simlock-device-host-` name), a reference and the defaults.
- `device-hosts-inline`: inline tokens, which Node moves to the store and writes back on load.
  Its `secrets/` folder is the files Node wrote, so the after file is answered.

The `source-control-hosts*` fixtures cover `sourceControlHosts` for the kinds in
`host-secret-fields.json`:

- `source-control-hosts`: GitHub `tokens` per server host (a stored token, a reference under an
  untrimmed upper-case host that Node writes first and lowercased, an empty token, a marker
  with no file), a stored `signIns` entry and the plain `hosts`; a stored GitCafe `token`; empty
  TanStack fields; a Bitbucket reference, a marker over an empty file and the plain `email`.
- `source-control-hosts-inline`: inline tokens, moved and written back like the others.

`legacy-github`'s `secrets/` folder is the token Node moved to its new name while migrating, so
its after file is answered.

`secret-providers` covers `withoutUnknownSecretProviderConfigs`: a known kind with untrimmed
fields and an unknown key, an unknown kind whose fake `config` Node never sends, and a known
kind with no config.

`host-secret-fields.json` is each source control kind's plain and secret settings fields and the
secret provider kinds whose config Node sends, as Node's definitions list them.

The `inference-servers*`, `text-generators*` and `provider-config-secrets*` fixtures cover the
`apiKey` of `inferenceServers` and `textGenerators` and the driver `config` secret fields
(`providerSecretFields`: antigravity `apiKey`, opencode `serverPassword`):

- `inference-servers`: `local` stored (`secrets/inference-server-bG9jYWw-YXBpS2V5.bin`), with
  untrimmed texts, `maxConcurrency`, an untrimmed `fallbackServerId`, a `watchdog` with an unknown
  key, `thinkingLevels` and an unknown key; `backup` a `SecretReference` with spaces and an extra
  key; `nofile` marked stored with no file; `empty` marked stored over an empty file; `bare` no
  `apiKey`; `blank` an empty key. A provider instance links to `local` with an untrimmed
  `inferenceServerId`.
- `text-generators`: `writer` stored and selected for text generation, with untrimmed texts and
  an unknown key; `claudeish` a reference; `nofile`, `empty` and `bare` as above.
- `text-generators-disabled`: the selection names a disabled generator under the `local`
  fallback policy, and the only enabled instance links to a disabled server, so it is not local
  and Node keeps the selection.
- `provider-config-secrets`: antigravity `apiKey` stored, a reference, marked stored with no file,
  and empty; an opencode `serverPassword` per server host (an untrimmed upper-case host stored, a
  reference that Node writes first).
- `*-inline`: inline keys, which Node moves to the store and writes back on load. Their `secrets/`
  folders are the files Node wrote, so the after files are answered.

`secrets-stored` is now answered for every client.

## Unknown keys hand back

A key that a secret-bearing struct does not list (a provider instance and its `environment`
variables, a `SecretReference`, a usage limit source, an SSH, Expo or Simlock device host, an
inference server and its `watchdog`, a text generator, a secret provider) or that
`ServerSettings` itself does not list may be a field a newer Node added, possibly a secret, which
Rust would drop. Rust hands such a file back. Node drops these keys, so the inputs of
`cloud-speech-secrets`, `device-hosts`, `inference-servers`, `secret-providers`,
`text-generators` and `usage-limit-sources` (which hold one) now hand back, while their after
files (which Node rewrote without them) are still answered. `plain-edited` and
`instance-env-secrets` keep their unknown keys after Node starts, so both files hand back;
`plain-edited-known-keys` and `instance-env-secrets-known-keys` are the same files without those
keys, recorded from Node. Their answers are byte for byte the ones Node gave for the originals.

## `projectSettingsOverrides`

`project-overrides` covers `projectSettingsOverrides` (`keepUnknownOverrideKeys`): every known
field, untrimmed texts, the persisted `responseStreamingMode: "token"` (answered as `paragraph`),
a legacy text `sourceControlWritingStyle`, per-instance `providerInstances`, unknown keys before,
between and after the known ones, and an empty entry. Node encodes the known keys in
`ProjectSettingsOverrides` order and then the unknown keys as written. The file's
`projectAutoPullOverrides` does not match the overrides on purpose: Node answers the legacy maps
as the file holds them (`deriveLegacyProjectOverrides` only runs when Node writes).

Node's startup sweep (`ProjectSettingsOverrideSweep`) removes the overrides of projects that are
not in `projection_projects`, so this fixture is recorded in two steps: start Node once on the
fresh base directory with `{"projectSettingsFolded":true}` and stop it, insert one
`projection_projects` row per id in `fixtures/project-overrides/projects.txt` into
`<base>/userdata/statev2.sqlite`, then copy the fixture's `settings.json` in and record as above.
The fixture configures `providerInstances.codex`, so Node does not rewrite the file at startup.
