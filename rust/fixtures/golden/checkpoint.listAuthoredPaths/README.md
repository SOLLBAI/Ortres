# checkpoint.listAuthoredPaths goldens

Node's real `GitVcsDriver.checkpoints.listAuthoredPaths` on the scenario repositories that
`turn_diff_authored::tests::scenario` builds (all synthetic, in temp directories):

- `imported`: a fast-forward pull brings `up.txt` during the turn; the turn commits `mine.txt` and
  leaves `wip.txt` uncommitted; `early.txt` was dirty before the turn.
- `merge`: a local commit, then a conflicting merge of upstream resolved by hand.
- `unmoved`: HEAD did not move (`null`).
- `reset`: HEAD was reset to an older commit.

`node.ndjson` is the output of `record.mts` (sorted path lists; for `imported` also
`diffCheckpoints` with `filePaths: ["mine.txt", "wip.txt"]`), pasted into the Rust tests.

## Recording

```sh
cd rust
ORTRES_AUTHORED_RECORD_DIR="$tmp/rec" cargo test -p ortresd build_scenarios_for_recording -- --ignored
# a directory whose node_modules is (a junction to) a checkout's apps/server/node_modules
ORTRES_SRC=file:///path/to/checkout/apps/server/src/ node record.mts "$tmp/rec" imported merge unmoved reset
```
