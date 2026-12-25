# projects.writeFile

`node.ndjson` is Node's answer to `cases.json`, recorded on Windows with
`apps/server/scripts/rust-rpc-golden.ts` against a throwaway server, in one run over the folder
`tree.json` describes. `<ROOT>` stands for that folder, a managed worktree of the server.
`files.json` holds the files of `tree.json` as Node left them.

Errors keep only their `_tag` and `failure`: they carry machine paths, and Rust hands every
failing request back to Node rather than answering it.
