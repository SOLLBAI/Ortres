# `projectClones`

One sequence of requests over `projectClone.start`, `projectClone.cancel`, `projectClone.retry` and
`subscribeProjectClones`, recorded on Node alone with an empty base directory and no network. Later
cases depend on the clones earlier ones left, so record them again as a whole.

- `<ROOT>/files/owner/ok.git` is a bare repository with one file in one commit. Without a file git
  reports no checkout.
- `127.0.0.1:<PORT>` takes every connection and never answers, so a clone from it runs until it is
  cancelled.
- `waitFor` holds a case back until those projects' clones are in that phase; a running one must also
  have reached the silent host.
- A subscription is recorded up to its first event, the list as it stands.

`startedAt` and `endedAt` are masked when compared, and so is `sequence`, which counts git's own
progress lines.

`project_clone_host::tests::answers_clients_as_node_did` replays the cases in ortresd.
