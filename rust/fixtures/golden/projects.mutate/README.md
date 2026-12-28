# `projects.mutate`

One sequence of requests, with the clones whose projects it deletes, answered by Node alone on an
empty home without network. Later cases depend on earlier ones, so record them again as a whole:

```sh
node rust/fixtures/golden/projects.mutate/record.mjs
```

- `<ROOT>` is a temporary folder with the empty folders `plain`, `extra` and `other`, and the bare
  repository `files/owner/ok.git`. `127.0.0.1:<PORT>` takes every connection and never answers.
- `then` holds the next case back until those projects' clones are in that phase; `null` is no clone.
- `look` names the paths whose existence after the case is recorded as `folders`.
- `node` marks payloads that ortresd leaves to Node.

`orchestrator_runtime::project_methods::tests::answers_clients_as_node_did` replays the cases.
