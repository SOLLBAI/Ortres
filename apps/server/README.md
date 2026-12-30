# JavaScript helper of the server

The server of Ortres is [`ortresd`](../../rust/crates/ortresd), written in Rust. This package holds
only the small program that `ortresd` starts for what needs JavaScript, with the user's own Node or
else the desktop app's runtime: the
SDKs of Cursor and Muse Code, speech, and the code of workflows.
