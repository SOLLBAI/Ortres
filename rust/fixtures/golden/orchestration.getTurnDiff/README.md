# orchestration.getTurnDiff / getFullThreadDiff goldens

Node's answers from a running server (`rust-rpc-golden.ts`, see `../README.md`), on the
repositories of `turn_diff::tests::tracked_scenario` (all synthetic) and the rows of `seed.sql`.
The scenario folder is written as `<root>`.

## Recording

1. `ORTRES_TRACKED_RECORD_DIR="$tmp/rec" cargo test -p ortresd build_tracked_scenario_for_recording -- --ignored`
2. Start a throwaway server on a fresh base directory once, to create the database, and stop it.
3. `sed "s|<root>|$tmp/rec|g" seed.sql | sqlite3 -bail "$tmp/base/userdata/statev2.sqlite"`, with
   `$tmp/rec` as a resolved path.
4. Start the server again, run the script on `cases.json`, and replace the folder with `<root>`.
