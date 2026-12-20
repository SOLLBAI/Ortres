# 2073 X542 LayoutCommandApprovalWrites analysis (refs #2073)

## Status
- #1878 X543 LayoutCommandApprovals CLOSED READY (commandHash, failed)

READY unblocked.

## Declarations in scope 52 lines workspace/LayoutCommandApprovalWrites.ts
- Comment Records and withdraws approvals of a project's `worktreeLayout` commands. An approval lets the server run that text, so only a person may give one: nothing an agent can call imports this.
- LayoutCommandApprovalWrites Context.Service ortres/workspace/LayoutCommandApprovalWrites {set input projectId ProjectId kind WorktreeLayoutCommandKind command string|null => Effect void TaskFolderError comment `command` is the text the person was shown; null withdraws the approval.}
- make Effect.gen sql SqlClient.SqlClient digest Digest.Digest return LayoutCommandApprovalWrites.of set Effect.fn LayoutCommandApprovalWrites.set function* {projectId kind command} if command === null yield* sql DELETE FROM layout_command_approvals WHERE project_id = ${projectId} AND kind = ${kind} pipe mapError failed return hash yield* commandHash digest command approvedAt DateTime.formatIso yield* DateTime.now yield* sql INSERT INTO layout_command_approvals (project_id, kind, command_hash, approved_at) VALUES (${projectId}, ${kind}, ${hash}, ${approvedAt}) ON CONFLICT (project_id, kind) DO UPDATE SET command_hash = excluded.command_hash, approved_at = excluded.approved_at pipe mapError failed
- layer Layer.effect LayoutCommandApprovalWrites make

## Tests: No TS test, write branch tests from own branches – test commandHash hashes command same different length 64, comment only person may give approval, set withdraws approval when command null, inserts approval when command Some, inserts with onConflict do update, service set withdraws and inserts.

## Rust plan
- File rust/crates/ortresd/src/workspace/layout_command_approval_writes.rs
- LayoutCommandApprovalWrites service struct
- SetInput project_id String kind String command Option String comment `command` is the text the person was shown; null withdraws the approval.
- command_hash command &str => String sha256 hex 64 chars
- LayoutCommandApprovalRecord project_id kind command_hash approved_at String ISO
- set_approval async project_id &str kind &str command Option &str => Result Option Record if None DELETE FROM layout_command_approvals WHERE project_id = projectId AND kind = kind simulate delete Ok None else hash command_hash approved_at Utc now rfc3339 millis INSERT ON CONFLICT DO UPDATE Ok Some Record
- LayoutCommandApprovalWritesService struct set async input SetInput => Result () Error Effect.fn LayoutCommandApprovalWrites.set if command null DELETE else INSERT ON CONFLICT DO UPDATE
- make fn -> Service
- layer fn -> Service

## Files
- rust/crates/ortresd/src/workspace/layout_command_approval_writes.rs and mod line in lib.rs/main.rs #[path = "workspace/layout_command_approval_writes.rs"] mod layout_command_approval_writes;

## Self-check strings
- Records and withdraws approvals of a project's `worktreeLayout` commands. An approval lets the server run that text, so only a person may give one: nothing an agent can call imports this. exact comment
- `command` is the text the person was shown; null withdraws the approval. exact comment for set input
- DELETE FROM layout_command_approvals WHERE project_id = ${projectId} AND kind = ${kind} exact SQL
- INSERT INTO layout_command_approvals (project_id, kind, command_hash, approved_at) VALUES (${projectId}, ${kind}, ${hash}, ${approvedAt}) ON CONFLICT (project_id, kind) DO UPDATE SET command_hash = excluded.command_hash, approved_at = excluded.approved_at exact SQL

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd -- layout_command_approval_writes

## Branch per rules
feat/2073-layout-command-approval single issue only
