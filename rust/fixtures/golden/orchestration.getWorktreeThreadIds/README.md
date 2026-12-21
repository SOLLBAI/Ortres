# orchestration.getWorktreeThreadIds

`node.ndjson` is Node's answer to `cases.json`, recorded with
`apps/server/scripts/rust-rpc-golden.ts` against a throwaway server whose database was seeded with
`../shell_snapshot/schema.sql` and `../shell_snapshot/world2.sql`.

Seed `<base-dir>/userdata/statev2.sqlite` from those two files, boot the server once, then re-run
the seed immediately before recording. Startup workers (settlement, PR sync) rewrite `updated_at`,
which changes the `updated_at ASC, thread_id ASC` order these cases assert. The paths are POSIX, so
they exercise case-sensitive comparison on every host.
