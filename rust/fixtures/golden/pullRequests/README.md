# pullRequests.diffFileContents, filesViewed, setThreadResolution and stack

Each of the four folders `pullRequests.<method>` holds `cases.json`, Node's answers in `node.ndjson`
and in `host.json` what a fake GitHub was asked and answered meanwhile. `record.mjs` writes the last
two: one throwaway server, the methods in that order, on macOS (it keeps the server off the network
with `sandbox-exec`). `p1` stands for the project's id.

Replayed by `pull_request_service::live::tests::golden` in `ortresd`, which compares whole answers
and every request made of the host.

# The reads

`record-reads.mjs` does the same, on any system, for `activity`, `changeBreakdown`, `checks`,
`detail`, `labelCandidates`, `preview`, `reviewerCandidates`, `summary`, `threadComments`, `routing`,
`routingIdentity`, `filterOptions`, `list` and `listStats`, in that order. Its GitHub is
`github-reads.mjs`; instead of `sandbox-exec`, `only-this-machine.mjs` keeps every Node process of the
recording off the network. `p1` is the project of `acme/web`, `p2` that of `acme/api`, which GitHub's
search does not cover, and `<ROOT>` the folder both are in.

Replayed by `golden::reads`. Times of reading, and the list versions counted from them, are left out
of the comparison; reads that run side by side may reach the host in either order.

# pullRequests.invalidate, reportState, setFilesViewed and the two refresh streams

`record-live.mjs` writes these from a server of its own, in the order `reportState`, `invalidate`,
`setFilesViewed`, then the streams, which it follows for 20 revisions while a second client
invalidates everything or links pull requests to a thread. It runs on Windows too: a module loaded
before the server refuses connections that leave the machine and the installed `gh`.

Replayed by `pull_request_service::live::tests::refreshing`. The revisions of the streams are
Node's to raise, so that test raises the recorded ones as Node would and compares what clients get.

# The writes

The nine methods that write (`comment`, `updateComment`, `update`, `submitReview`, `replyToThread`,
`setReaction`, `requestReviewers`, `setLabels`, `runAction`) have folders of the same shape, written
by `record-writes.mjs` on Windows, macOS or Linux: one server again, in that order, with
`removeAgentCreditsOnMerge` on. `only-this-machine.mjs` keeps it off the network and away from an
installed `gh`. `observedAt` is the time of the answer, so it is not compared. Replayed by
`pull_request_service::live::tests::writes`, in the same way.
