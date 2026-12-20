# 2074 X544 WorkspacePaths analysis (refs #2074)

## Status
- #1944 X794 HostProcess CLOSED READY

READY unblocked.

## Declarations in scope 212 lines workspace/WorkspacePaths.ts
- WorkspaceRootNotExistsError TaggedError WorkspaceRootNotExistsError workspaceRoot String normalizedWorkspaceRoot String message Workspace root does not exist: ${normalizedWorkspaceRoot}
- WorkspaceRootCreateFailedError TaggedError WorkspaceRootCreateFailedError workspaceRoot String normalizedWorkspaceRoot String cause Defect message Failed to create workspace root: ${normalizedWorkspaceRoot}
- WorkspaceRootStatFailedError TaggedError WorkspaceRootStatFailedError workspaceRoot String normalizedWorkspaceRoot String phase Literals validate-existing verify-created cause Defect message Failed to stat workspace root '${normalizedWorkspaceRoot}' during '${phase}'.
- WorkspaceRootNotDirectoryError TaggedError WorkspaceRootNotDirectoryError workspaceRoot String normalizedWorkspaceRoot String message Workspace root is not a directory: ${normalizedWorkspaceRoot}
- WorkspacePathOutsideRootError TaggedError WorkspacePathOutsideRootError workspaceRoot String relativePath String message Workspace file path must be relative to the project root: ${relativePath}
- WorkspacePathsError Union 5 errors
- WorkspacePaths Context.Service ortres/workspace/WorkspacePaths normalizeWorkspaceRoot workspaceRoot string options createIfMissing boolean => Effect string WorkspaceRootNotExistsError|CreateFailedError|StatFailedError|NotDirectoryError resolveRelativePathWithinRoot input workspaceRoot string relativePath string => Effect {absolutePath string relativePath string} WorkspacePathOutsideRootError
- make Effect.gen fs FileSystem FileSystem path Path Path statWorkspaceRoot Effect.fn statWorkspaceRoot workspaceRoot string normalizedWorkspaceRoot string phase WorkspaceRootStatFailedError phase => fs stat normalizedWorkspaceRoot pipe matchEffect onFailure cause reason._tag NotFound ? succeed null : fail new WorkspaceRootStatFailedError workspaceRoot normalizedWorkspaceRoot phase cause onSuccess succeed, normalizeWorkspaceRoot Effect.fn normalizeWorkspaceRoot workspaceRoot options => normalizedWorkspaceRoot path.resolve expandHomePath workspaceRoot.trim() HomeDirectory let workspaceStat yield* statWorkspaceRoot workspaceRoot normalizedWorkspaceRoot validate-existing if !workspaceStat && options?.createIfMissing yield* fileSystem.makeDirectory normalizedWorkspaceRoot recursive true pipe mapError cause => new WorkspaceRootCreateFailedError workspaceRoot normalizedWorkspaceRoot cause workspaceStat yield* statWorkspaceRoot workspaceRoot normalizedWorkspaceRoot verify-created if !workspaceStat return new WorkspaceRootNotExistsError workspaceRoot normalizedWorkspaceRoot if workspaceStat.type !== Directory return new WorkspaceRootNotDirectoryError workspaceRoot normalizedWorkspaceRoot return normalizedWorkspaceRoot, resolveRelativePathWithinRoot Effect.fn resolveRelativePathWithinRoot input if isAbsolute relativePath return new WorkspacePathOutsideRootError workspaceRoot relativePath absolutePath path.resolve workspaceRoot relativePath // Only the host separator becomes `/`: on POSIX `\` is a file name character. relativeToRoot path.relative workspaceRoot absolutePath replaceAll sep / if relativeToRoot.length===0 || relativeToRoot===. || relativeToRoot.startsWith ../ || relativeToRoot===.. || isAbsolute relativeToRoot return new WorkspacePathOutsideRootError workspaceRoot relativePath return {absolutePath relativePath relativeToRoot}
- layer Layer.effect WorkspacePaths make

## Tests
WorkspacePaths.test.ts 3 cases: create missing, reject escape, backslash keep on non-win32

## Rust plan
- File rust/crates/ortresd/src/workspace/workspace_paths.rs
- WorkspaceRootNotExistsError workspace_root normalized_workspace_root message Workspace root does not exist: ${normalizedWorkspaceRoot}
- WorkspaceRootCreateFailedError workspace_root normalized_workspace_root cause message Failed to create workspace root: ${normalizedWorkspaceRoot}
- WorkspaceRootStatFailedError workspace_root normalized_workspace_root phase Literals validate-existing verify-created cause message Failed to stat workspace root '${normalizedWorkspaceRoot}' during '${phase}'.
- WorkspaceRootNotDirectoryError workspace_root normalized_workspace_root message Workspace root is not a directory: ${normalizedWorkspaceRoot}
- WorkspacePathOutsideRootError workspace_root relative_path message Workspace file path must be relative to the project root: ${relativePath}
- WorkspacePathsError enum NotExists CreateFailed StatFailed NotDirectory OutsideRoot
- expandHomePath path &str home &str => String if starts with ~/ format home trimmed / + path[2..] else if == ~ home else path
- normalize_workspace_root workspace_root &str normalized_workspace_root &str create_if_missing bool => Result String WorkspacePathsError simplified version: existence check, create_dir_all if create_if_missing, metadata, if NotFound NotExists, else StatFailed phase validate-existing or verify-created, if !is_dir NotDirectory, Ok normalized
- resolve_relative_path_within_root workspace_root &str relative_path &str => Result (String String) WorkspacePathsError if relative is_absolute return OutsideRoot, absolute_path join workspace_root relative_path canonicalize or join, relativeToRoot strip_prefix workspace_path or canonical version, replace MAIN_SEPARATOR with / comment Only the host separator becomes `/`: on POSIX `\` is a file name character., if empty . ../ .. absolute return OutsideRoot, Ok (absolutePath string, relativeToRoot)
- Tests 10 cases: not exists error message, create failed message, stat failed message, not directory message, outside root message, expand_home_path cases ~/custom ~ absolute relative, rejects absolute, rejects dot and dotdot and empty, accepts relative file.txt subdir/file.txt, backslash is filename on POSIX comment Only the host separator becomes `/`: on POSIX `\` is a file name character.

## Files
- rust/crates/ortresd/src/workspace/workspace_paths.rs and mod line in lib.rs/main.rs mod workspace_paths

## Self-check strings
- Workspace root does not exist: ${normalizedWorkspaceRoot} exact
- Failed to create workspace root: ${normalizedWorkspaceRoot} exact
- Failed to stat workspace root '${normalizedWorkspaceRoot}' during '${phase}'. exact
- Workspace root is not a directory: ${normalizedWorkspaceRoot} exact
- Workspace file path must be relative to the project root: ${relativePath} exact
- Only the host separator becomes `/`: on POSIX `\` is a file name character. exact comment

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd -- workspace_paths

## Branch per rules
feat/2074-workspace-paths single issue only
