# ortresd-spike (#977)

Throwaway spike, not for merging. An axum server on `127.0.0.1:<port>/ws` (no auth) that speaks
effect-rpc JSON frames and answers `projects.listEntries` like the Node server.

```sh
cargo build --release
# Copy the database read-only with VACUUM INTO, then serve from the copy.
target/release/ortresd-spike --copy-from ~/.ortres/userdata/statev2.sqlite --db <tmp>/statev2.sqlite
target/release/ortresd-spike --db <tmp>/statev2.sqlite --port 38978
```

- `Ping` gets `Pong`. Any other request tag gets an `Exit` failure (`Die`).
- Only the `directoryPath` form of `projects.listEntries` is ported (the file tree). Without
  `directoryPath`, Node answers from its fuzzy search index; the spike fails that request.
- `verify/rpc-compare.ts` calls both servers through effect's `RpcClient`;
  `verify/raw-compare.mjs` records the raw reply frames.

## Results (Windows, 2026-12-15)

- 18 `listEntries` cases (git-ignored files and folders, a nested repo, a Vietnamese folder name,
  `src/`, `./src`, `.git`, `../`, a missing path, a file, a missing root, the Ortres checkout):
  `RpcClient` results are equal. 21 of 22 raw frames are byte-identical; the one that differs
  is `server.probe`, which the spike fails on purpose.
- `tools/memcheck.ps1 -Name ortresd-spike -Seconds 60` while 25 rounds of the cases ran:
  `PEAK_MB=15`, `IDLE_MB=2`. The spike itself stays near 2–3 MB. The rest of the peak is the
  `git check-ignore` children. The Node server answering the same requests used 348 MB.

## Encoding surprises

- `/ws` returns 426 without `?orchestrationProtocol=2`.
- `Schema.Defect` causes are encoded as `{name, message, cause?}` and nest. So the wire carries
  libuv's errno text, e.g. `ENOENT: no such file or directory, realpath '<path>'`. A Rust port
  must rebuild those strings or the frames differ.
- Unknown tags fail as `Die` `"Unknown request tag: <tag>"`. An invalid payload fails as `Die`
  carrying the schema issue text, not as a typed error.
- Spawning `git` with `CREATE_NO_WINDOW` still starts a hidden `conhost.exe` (~6 MB each);
  `DETACHED_PROCESS` avoids it.
- Symlinks were not tested: this machine cannot create them without Developer Mode.
