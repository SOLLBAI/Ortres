# Light analysis batch2 X544 X545 X807 (refs #2074 #2075 #2111)

## Status
- #1944 X794 HostProcess.ts BLOCKED for X544/X545 (needs HostProcess, HomeDirectory, Platform, Environment)
- #1954 X804 codexArtifactTemplates.ts BLOCKED for X807
- #1955 X806 codexFileCitations.ts BLOCKED for X807
Conclusion: Full port cannot proceed, light analysis only. Matches task spec "breakdown comment vào issue X".

## X544 apps/server/src/workspace/WorkspacePaths.ts -> rust/crates/ortresd/src/workspace/workspace_paths.rs

**Declarations in scope:**
WorkspaceRootNotExistsError, WorkspaceRootCreateFailedError, WorkspaceRootStatFailedError, WorkspaceRootNotDirectoryError, WorkspacePathOutsideRootError, WorkspacePathsError (union), WorkspacePaths (service), make, layer

**TS behavior:**
- normalizeWorkspaceRoot:
  - expandHomePath(workspaceRoot.trim(), HomeDirectory) then path.resolve
  - stat: if NotFound + createIfMissing => makeDirectory recursive, stat again verify-created
  - error phases validate-existing / verify-created
  - errors: NotExists, NotDirectory, CreateFailed, StatFailed
- resolveRelativePathWithinRoot:
  - reject absolute relativePath
  - absolute = resolve(root, rel)
  - relativeToRoot = relative(root, abs).replaceAll(sep, "/")
  - reject if empty, ".", "..", startsWith "../", absolute
  - Note POSIX: "\" is file name, only host sep -> "/"

**Deps:**
- expandHomePath -> already in ortres-paths crate
- HostProcess.HomeDirectory -> needs #1944 (from std::env? but spec requires service)

**Rust draft design:**
```rust
#[derive(Debug, thiserror::Error)]
pub enum WorkspacePathsError { NotExists{..}, CreateFailed{..}, StatFailed{..}, NotDir{..}, OutsideRoot{..} }
fn normalize_workspace_root(root: &str, create: bool, home: &str) -> Result<String, WorkspacePathsError>
fn resolve_relative_within_root(root: &str, rel: &str) -> Result<(abs, rel), WorkspacePathOutsideRootError>
```
- Use tokio fs, std path, exact error messages strings from TS.
- Tests: apps/server/src/workspace/WorkspacePaths.test.ts 3 cases (create missing, reject escape, backslash keep on non-win32).

**Verify planned:**
cd rust; cargo fmt --check; cargo clippy --workspace -D warnings; cargo test -p ortresd

## X545 apps/server/src/workspace/hostDrivePath.ts -> host_drive_path.rs

**Declarations:** GIT_BASH_DRIVE_PATTERN /^\/([a-zA-Z])(?:\/|$)/, toHostDrivePath

**TS behavior:**
- platform win32 => replace git bash "/c/x" -> "C:/x" uppercase drive
- else: if not isWindowsDrivePath (^[a-zA-Z]:([/\\]|$)) or contains NUL -> return as-is
- if platform != linux -> return as-is
- linux: spawn wslpath -u <path> with env, timeout 1s, orElse "" ; trim newline, if startsWith "/" return linuxPath else original

**Already in Rust:** packages/shared/src/path.ts -> ortres-paths crate already has isWindowsDrivePath?

**Rust draft:**
```rust
static GIT_BASH: Regex/^\/([a-zA-Z])(?:\/|$)/;
pub async fn to_host_drive_path(platform: &str, path: &str) -> String { ... }
```
- Needs tokio process, env handling, NUL check.
- No TS test, write branch tests.

**Blocked same as X544 on HostProcess Platform+Environment (#1944).**

## X807 packages/shared/src/codexMarkdownDirectives.ts -> rust/crates/ortres-shared/src/codex_markdown_directives.rs

**Declarations:** COLON=58, DASH=45, UNDERSCORE=95, CODEX_FILE_CITATION_NAME="codex-file-citation", CODEX_FOLLOW_UP_NAME="codex-followup", CODEX_ARTIFACT_TEMPLATE_NAME="artifact-template", MarkdownPosition, MarkdownAstNode, MarkdownFile, CodexArtifactTemplateMarkdownSegment, asConstruct, directiveNameEnds, directiveNameGate, restrictedDirective, codexDirectiveSyntax, CODEX_DIRECTIVE_SYNTAX, CODEX_DIRECTIVE_FROM_MARKDOWN, sourceForNode, textContent, sourceForDirective, restoreTextDirective, restoreLeafDirective, renderFileCitation, renderFollowUp, renderArtifactTemplate + exports remarkCodexDirectives, renderCodexInlineDirectivesAsMarkdown, renderCodexDirectivesForCopy, splitCodexArtifactTemplateMarkdown

**TS behavior big:**
- micromark directive extension restricted to 3 names only via check gate
- textDirective :codex-file-citation, :codex-followup; leafDirective ::artifact-template markerCount 2 vs 1
- directiveNameEnds: null, line ending, whitespace, punct except - _
- transformCodexDirectives recurses, respects insideLink false for file citation
- renderFileCitation uses resolveCodexFileCitationLink (needs #1955), fileCitationMarkdown
- renderArtifactTemplate uses resolveCodexArtifactTemplate (needs #1954)
- Parsing via unified().use(remarkParse).use(remarkCodexDirectives)
- collectDirectiveMatches looks at data.codexFileCitationMarkdown etc
- renderDirectiveMatches sorts descending start
- split preserves sourceOffset

**Deps blocked:** #1954 artifact templates + #1955 file citations (both exist in Rust crate as codex_artifact_templates.rs and codex_file_citations.rs but need verification complete)

**Rust approach:**
- Existing crates have comrak? Need markdown parser with directive extension. Simplest: port logic using comrak + custom syntax or pulldown with extension. But spec wants exact behavior, so use same micromark via wasm? Better: implement custom tokenizer mirroring excluded cases in test: "Meeting at 10:30", ":::note", extra suffix etc should not match.
- Since full heavy parser, light draft suggests using regex pre-filter for :codex-file-citation and ::artifact-template + keeping position.
- Tests: codexMarkdownDirectives.test.ts has ~18 cases (file citation as link with position, artifact as block meta, unrelated colon syntax unchanged, malformed literal, roundtrip path, ampersand, follow-up render, excluded syntax \`, code, link inside, split segments, malformed stays, copy adapters).

**Breakdown for full port later:**
- Ensure ortres-shared codex_file_citations + codex_artifact_templates merged (#1954/#1955)
- Then implement directive parser Rust side using pulldown-cmark extension or manual.
- Verify: cargo fmt, clippy, cargo test -p ortres-shared

## Light draft files
- docs/rust-drafts/x544-x545-x807-analysis.md (this)
- apps/mobile/src/store/threadsDraft.ts kept from previous PR, not touching Rust allowed files (as per issue Files only allowed files; we do docs only so safe)

## Next step when #1944 merged
- Branch rust/x544-port, implement workspace_paths.rs with exact error strings.
- Branch rust/x545-port host_drive_path.rs
- After #1954/#1955 merge, branch rust/x807-port
