# filesystem.getMetadata

`node.ndjson` is Node's answer to `cases.json`, recorded on Windows with
`apps/server/scripts/rust-rpc-golden.ts` against a throwaway server.

Before recording, build `tree.json` under a scratch folder and fill the placeholders:
`<ROOT>` is that folder with `/`, `<ROOT_BACKSLASH>` the same with `\`, `<ROOT_GITBASH>`
its Git Bash form (`/c/...`) and `<BASE>` the server's `--base-dir` with `/`. Put the
placeholders back before committing. `crates/ortres-fs/tests/get_metadata_golden.rs`
rebuilds the tree and fills the same placeholders.
