# pullRequests.diffFileContents, filesViewed, setThreadResolution and stack

Each of the four folders `pullRequests.<method>` holds `cases.json`, Node's answers in `node.ndjson`
and in `host.json` what a fake GitHub was asked and answered meanwhile. `record.mjs` writes the last
two: one throwaway server, the methods in that order, on macOS (it keeps the server off the network
with `sandbox-exec`). `p1` stands for the project's id.

The nine methods that write (`comment`, `updateComment`, `update`, `submitReview`, `replyToThread`,
`setReaction`, `requestReviewers`, `setLabels`, `runAction`) have folders of the same shape, written
by `record-writes.mjs` on Windows, macOS or Linux: one server again, in that order, with
`removeAgentCreditsOnMerge` on. `only-this-machine.mjs` keeps it off the network and away from an
installed `gh`. `observedAt` is the time of the answer, so it is not compared. They are replayed by
`pull_request_service::live::tests::writes`.

The first four are replayed by `pull_request_service::live::tests::golden`. Both tests, in `ortresd`,
compare whole answers and every request made of the host.
