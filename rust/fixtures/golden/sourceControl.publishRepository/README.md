# sourceControl.publishRepository

`node.ndjson` is Node's answer to `cases.json`, recorded on macOS from a throwaway server over a
fake Forgejo on loopback, speaking the websocket protocol as a client does. `host.json` is what that
fake was asked and answered, all of it by the `gt` CLI. `<ROOT>` stands for the run's folder and
`<PORT>` for the fake's port. The repository the fake says it made is a bare one in that folder, so
the push needs no network; `nowhere` is not there, so its push fails. Every case starts from the
same checkouts.

Replayed by `source_control::source_control_rpc::golden_tests` in `ortresd`, which also compares the
body of each creation with the recorded one.
