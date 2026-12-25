# sourceControl.appRepositories

`node.ndjson` is Node's answer to `cases.json`, recorded on Windows from a throwaway server over a
fake Forgejo on loopback, speaking the websocket protocol as a client does. `host.json` is what that
fake was asked and answered; `client` says whether the server or the `gt` CLI asked. `<ROOT>` stands
for the run's folder and `<PORT>` for the fake's port. Times are masked when compared, and so is the
cause of a tracker error's cause, which ortresd does not carry.

Replayed by `source_control::source_control_rpc::golden_tests` in `ortresd`.

Only the empty list is recorded: an app sign-in exists for GitHub alone, over HTTPS, which the fake does not serve.
