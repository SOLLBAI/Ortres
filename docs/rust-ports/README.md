# Rust port design drafts: heavy batch X296, X299, X323, X338, X855

Working design notes for the five X-list issues in this batch. They record dependency
verification, target module layout, type mapping, state/concurrency design, exact
constants/messages, test checklists, and open questions before implementation starts.

| Issue | Port | TS source | Rust target | Dependency status |
| --- | --- | --- | --- | --- |
| #2043 | X296 | `apps/server/src/preview/Manager.ts` | `rust/crates/ortresd/src/preview/manager/mod.rs` | Ready (`#1971` landed) |
| #2044 | X299 | `apps/server/src/preview/PreviewBrowser.ts` | `rust/crates/ortresd/src/preview/preview_browser/mod.rs` | Partially blocked (`layer` needs `ServerConfig`) |
| #2047 | X323 | `apps/server/src/process/windowsTcpListeners.ts` | `rust/crates/ortresd/src/process/windows_tcp_listeners.rs` | Ready (`#1971` landed) |
| #2048 | X338 | `apps/server/src/project/WorktreeSetupTracker.ts` | `rust/crates/ortresd/src/project/worktree_setup_tracker.rs` | Ready (`#1951` landed) |
| #2121 | X855 | `packages/shared/src/teamWorkflow.ts` lines 321+ | `rust/crates/ortres-shared/src/team_workflow/extract_mermaid_block.rs` | Ready (`#1976` landed) |

Detailed notes:

- [X296 PreviewManager (#2043)](./x296-preview-manager.md)
- [X299 PreviewBrowser (#2044)](./x299-preview-browser.md)
- [X323 windowsTcpListeners (#2047)](./x323-windows-tcp-listeners.md)
- [X338 WorktreeSetupTracker (#2048)](./x338-worktree-setup-tracker.md)
- [X855 teamWorkflow part 2 (#2121)](./x855-team-workflow-part2.md)

Dependency verification was against `origin/main` at `60bb93274`, which this branch
includes. Existing Rust modules in the workspace use `#![allow(dead_code)]`, plain
`Result`/`async fn` with explicit service structs, and `pretty_assertions` in tests;
each port should follow that local pattern. Tests in the issues run from `rust/`:

```
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd        # or -p ortres-shared for X855
```
