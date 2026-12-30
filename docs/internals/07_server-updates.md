# Server updates

## Launcher ownership and compatibility

A [stable launcher](../../rust/crates/ortresd/src/command_line/service_launcher.rs) owns the
runtime selected by systemd, launchd, or Task Scheduler and keeps the durable service state. A
server child selects an update in that state file, by the launcher's own checks, and ends; it never
rewrites its service definition. Foreground CLI processes do not self-update.

Remote updates replace only the server, not the launcher, so every existing background service
lags behind after a launcher-protocol bump. Keep new server runtimes compatible with the previous
launcher protocol unless impossible, and validate protocol compatibility during preflight.

Installations use exact versions and stage/preflight before publishing an immutable runtime so
restarts never depend on npm cache eviction or a moving tag.

## Commit boundary and database rollback

1. Record the pending update durably (atomic rename + fsync) before stopping the old child.
2. Refuse the update if a database snapshot will not fit on disk. After the old child exits, snapshot
   SQLite (main, WAL, SHM) once per update so failed trial migrations are reversible without down
   migrations. Never overwrite that snapshot on retry. Files outside SQLite (such as attachments)
   are outside this rollback boundary. An `ortresd` started by an older release can outlive a server
   the launcher had to kill, so both the snapshot and the restore first wait for its lock files.
3. Start the new runtime as a [trial](../../rust/crates/ortresd/src/service_launcher/trial.rs).
   It must finish migrations, acquire fallible dependencies, and bind HTTP before reporting
   `prepared` in a file.
4. Only after the launcher commits the new version durably, in the state file, may the child start
   accepting work. A failed or timed-out trial stops and restores the snapshot before booting the
   old version.

A trial that sees no commit ends by itself, so it also rolls back under a launcher that does not
read the `prepared` file.

## Client acknowledgement

An accepted update RPC is only pending. Clients correlate the launcher's update ID with the
reconnected ready state to distinguish commit from rollback. Desktop updates use a two-phase handoff
(prepare token while connected, commit after receiving it) because installing stops the bundled
backend.

## Recovering interrupted threads

- On startup, retire effects tied to the lost process before admitting new work.
- Persist restart-continuation intent in the durable outbox and wait for activation before running
  it so slow providers never delay readiness or the launcher's commit boundary.
- Cap consecutive crash recoveries per unfinished turn so a crashing turn cannot loop forever.
- Never auto-continue a turn that is archived, settled, snoozed, user-stopped, or waiting on a
  blocking user action (approval, question, or secret).
