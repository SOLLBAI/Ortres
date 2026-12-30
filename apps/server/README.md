# JavaScript helper of the server

The server of Ortres is [`ortresd`](../../rust/crates/ortresd), written in Rust. This package holds
only the small program that `ortresd` starts with the user's own Node for what needs JavaScript: the
SDKs of Cursor and Muse Code, speech, and the code of workflows.
