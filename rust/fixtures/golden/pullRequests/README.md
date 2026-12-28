# pullRequests.diffFileContents, filesViewed, setThreadResolution and stack

Each of the four folders `pullRequests.<method>` holds `cases.json`, Node's answers in `node.ndjson`
and in `host.json` what a fake GitHub was asked and answered meanwhile. `record.mjs` writes the last
two: one throwaway server, the methods in that order, on macOS (it keeps the server off the network
with `sandbox-exec`). `p1` stands for the project's id.

Replayed by `pull_request_service::live::tests::golden` in `ortresd`, which compares whole answers
and every request made of the host.

# pullRequests.invalidate, reportState, setFilesViewed and the two refresh streams

`record-live.mjs` writes these from a server of its own, in the order `reportState`, `invalidate`,
`setFilesViewed`, then the streams, which it follows for 20 revisions while a second client
invalidates everything or links pull requests to a thread. It runs on Windows too: a module loaded
before the server refuses connections that leave the machine and the installed `gh`.

Replayed by `pull_request_service::live::tests::refreshing`. The revisions of the streams are
Node's to raise, so that test raises the recorded ones as Node would and compares what clients get.
