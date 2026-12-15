# projects.readFile

`node.ndjson` is Node's answer to `cases.json`, recorded on Windows with
`apps/server/scripts/rust-rpc-golden.ts` against a throwaway server, with the same
placeholders as `../filesystem.getMetadata/README.md`. `tree.json` entries with
`repeat` are `repeat × count` followed by `tail`.

Contents over 1,000 characters are stored as `contentsSha256`. Errors keep only their
`_tag` and `failure`: they carry machine paths, and Rust hands every failing request
back to Node rather than answering it.
