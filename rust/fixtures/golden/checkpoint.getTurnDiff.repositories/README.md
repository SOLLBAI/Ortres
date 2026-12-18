# checkpoint.getTurnDiff.repositories goldens

Node's real `CheckpointDiffQuery.getTurnDiff` / `getFullThreadDiff` (real `CheckpointStore`,
`VcsDriverRegistry` and git; only `ThreadManagementService.getCheckpointContext` is mocked to
return the projection) on the tracked-repository scenario that
`turn_diff::tests::tracked_scenario` builds in a temp directory (all synthetic):

- `app`: the thread folder (root scope). Its turn-2 checkpoint changes `a.txt`, `api/stray.txt`
  and `sub/mod.txt`.
- `app/api`: a tracked repository nested in the thread folder. `nestedScopePaths` excludes it
  from the thread patch, so `api/stray.txt` is not in `diff`; its own patch is a repository.
- `app/sub`: a tracked repository listed in `app/.gitmodules`, so it stays in the thread patch.
  Only turn 2 recorded it, so it has no range and no repository entry.
- `lib`: tracked, recorded in both turns, unchanged: the numstat is empty, no entry.
- `docs`: tracked, changed, outside the thread folder: `relativePath` is `../docs`.
- `gone`: tracked, its folder does not exist: Node logs and skips it.

The temp root is replaced by `<root>` in `node.ndjson`, one line per request:
`turn 1..2`, `full thread to 2` and `turn 3..4 (missing)` (a missing to-checkpoint: `diff` is
`""` and `repositories` is `[]`).

## Recording

```sh
cd rust
ORTRES_TRACKED_RECORD_DIR="$tmp/rec" cargo test -p ortresd build_tracked_scenario_for_recording -- --ignored
# from a directory whose node_modules is (a junction to) a checkout's apps/server/node_modules
ORTRES_SRC=file:///path/to/checkout/apps/server/src/ node record.mts "$tmp/rec" | grep '^{"name"' > node.ndjson
```
