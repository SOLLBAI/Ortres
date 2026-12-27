# pullRequests.diffFileContents, filesViewed, setThreadResolution and stack

Each of the four folders `pullRequests.<method>` holds `cases.json`, Node's answers in `node.ndjson`
and in `host.json` what a fake GitHub was asked and answered meanwhile. `record.mjs` writes the last
two: one throwaway server, the methods in that order, on macOS (it keeps the server off the network
with `sandbox-exec`). `p1` stands for the project's id.

Replayed by `pull_request_service::live::tests::golden` in `ortresd`, which compares whole answers
and every request made of the host.
