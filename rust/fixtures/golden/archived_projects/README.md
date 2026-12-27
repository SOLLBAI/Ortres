# getArchivedShellSnapshot with projects (#1541)

`cases.json` lists the repositories and the projects on them. `world.sql` is what a running Node
server stored for them and one archived thread, and `node.json` its answer once it had looked up
every repository identity. Folders are written `<repos>/…`.

Record again from the repository root with `node rust/fixtures/golden/archived_projects/record.mjs`.
With the path of an `ortresd` binary it asks that server instead, and only prints what it answers.
