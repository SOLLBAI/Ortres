# 2051 X383 CodexHomeLayout 1-340 analysis (refs #2051)

## Status
- #1944 X794 HostProcess CLOSED READY (HomeDirectory)

READY unblocked.

## Declarations in scope 340 lines provider/Drivers/CodexHomeLayout.ts
- CodexHomeLayout interface mode direct | authOverlay sharedHomePath string effectiveHomePath string|undefined continuationKey string
- KNOWN_SHARED_DIRECTORIES array sessions archived_sessions sqlite shell_snapshots worktrees skills plugins cache logs mcp-oauth-locks thread-writer-locks
- Comment auth.lock guards the shadow home's private auth.json.
- PRIVATE_ENTRY_NAMES Set auth.json auth.lock models_cache.json
- Comment Finder maintains metadata separately for each directory, including shadow homes.
- SHADOW_LOCAL_ENTRY_NAMES Set log memories tmp .DS_Store
- Comment Shadow homes may create local runtime locks first; replace them with shared links because they guard shared state.
- REPLACEABLE_SHARED_RUNTIME_ENTRIES Set mcp-oauth-locks thread-writer-locks .sqlite-maintenance.lock
- resolveHomePath path Path home string value string|undefined => string expanded value && trim length>0 ? expandHomePath value home : path.join home .codex return path.resolve expanded
- resolveCodexHomeLayout Effect.fn resolveCodexHomeLayout config CodexSettings => Effect CodexHomeLayout never Path path home HomeDirectory sharedHomePath resolveHomePath path home config.homePath shadowHomePath config.shadowHomePath trim if length 0 return mode direct sharedHomePath effectiveHomePath config.homePath trim length>0 ? sharedHomePath : undefined continuationKey codex:home:${sharedHomePath} effectiveHomePath path.resolve expandHomePath shadowHomePath home return mode authOverlay sharedHomePath effectiveHomePath continuationKey codex:home:${sharedHomePath}
- Comment Codex accepts bundled plugins only from this path under CODEX_HOME. The shared config names the original home, so shadow homes must override it through their .tmp link.
- BUNDLED_MARKETPLACE openai-bundled
- quoteCliArg value string => string "${value.replace /["\\$`]/g \\$&}"
- codexHomeLaunchArgs path Path layout CodexHomeLayout launchArgs string => homePath layout.effectiveHomePath if mode !== authOverlay || homePath undefined return launchArgs source join homePath .tmp bundled-marketplaces BUNDLED_MARKETPLACE setting marketplaces.${BUNDLED_MARKETPLACE}.source=${JSON.stringify source} override -c ${quoteCliArg setting} User launch args come last so an explicit source still wins. return launchArgs.length>0 ? ${override} ${launchArgs} : override
- CodexShadowHomeContext sharedHomePath String effectiveHomePath String
- CodexShadowHomeFileSystemError TaggedError CodexShadowHomeFileSystemError ...CodexShadowHomeContext operation Literals readLink makeDirectory readDirectory remove symlink path String targetPath optional String entryName optional String cause Defect message Codex shadow home filesystem operation '${operation}' failed for '${path}'${target === undefined ? "" : ` to '${targetPath}'`}.
- CodexShadowHomePathConflictError TaggedError CodexShadowHomePathConflictError CodexShadowHomeContext message Codex shadow home path '${effectiveHomePath}' must be different from the shared home path '${sharedHomePath}'.
- CodexShadowHomeEntryConflictError TaggedError CodexShadowHomeEntryConflictError ...CodexShadowHomeContext entryName String linkPath String targetPath String message Cannot create Codex shadow home entry '${entryName}' because '${linkPath}' already exists and is not a symlink.
- CodexShadowHomePrivateEntrySymlinkError TaggedError CodexShadowHomePrivateEntrySymlinkError ...CodexShadowHomeContext entryName String path String message Codex shadow home private entry '${entryName}' at '${path}' must be a real file, not a symlink.
- CodexShadowHomeError Union FileSystem PathConflict EntryConflict PrivateEntrySymlink
- LinkState Missing NotSymlink Symlink target string
- isNotSymlinkError error PlatformError PlatformError => boolean cause error.reason.cause typeof object && cause !== null && code in cause && cause.code === EINVAL
- readLinkState Effect.fn CodexHomeLayout.readLinkState input fileSystem FileSystem sharedHomePath string effectiveHomePath string entryName string linkPath string => Effect LinkState CodexShadowHomeError return fileSystem.readLink linkPath map target => { _tag Symlink target } catchTags PlatformError cause if cause.reason._tag NotFound return succeed Missing if isNotSymlinkError cause return succeed NotSymlink return new CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation readLink path linkPath entryName cause
- removePrivateSymlink Effect.fn CodexHomeLayout.removePrivateSymlink input fileSystem FileSystem sharedHomePath effectiveHomePath entryName string => Effect void CodexShadowHomeError Path path privatePath join effectiveHomePath entryName state readLinkState ...linkPath privatePath if state _tag Symlink fileSystem.remove privatePath catchTags PlatformError cause => new CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation remove path privatePath entryName cause
- ensureSymlink Effect.fn CodexHomeLayout.ensureSymlink input fileSystem sharedHomePath effectiveHomePath entryName string => Effect void CodexShadowHomeError Path path target join sharedHomePath entryName link join effectiveHomePath entryName state readLinkState ...linkPath link createLink fileSystem.symlink target link catchTags PlatformError cause => new CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation symlink path link targetPath target entryName cause if state _tag NotSymlink if !REPLACEABLE_SHARED_RUNTIME_ENTRIES.has entryName return new CodexShadowHomeEntryConflictError sharedHomePath effectiveHomePath entryName linkPath link targetPath target if entryName === thread-writer-locks lockNames readDirectory link catchTags PlatformError cause => new CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation readDirectory path link entryName cause // Codex deletes a thread lock on release, so one that is left may still guard a live writer. Keep the local directory until a later setup finds none. if lockNames.some name => name.endsWith .lock && name !== .coordination.lock return logWarning Codex shadow home still has thread writer locks; it will share them on a later setup. path link fileSystem.remove link recursive true catchTags PlatformError cause => new CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation remove path link entryName cause return createLink if state _tag Missing return createLink resolvedExisting resolve dirname link target if resolvedExisting !== target fileSystem.remove link catchTags PlatformError cause => new CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation remove path link entryName cause createLink

Up to 340 lines, remainder 341-468 includes ensureShadowAuthIsPrivate etc not in scope for part 1 but noted.

## Tests: CodexHomeLayout.test.ts port every case

## Rust plan
- File rust/crates/ortresd/src/provider/drivers/codex_home_layout/mod.rs
- CodexHomeLayout mode sharedHomePath effectiveHomePath Option continuationKey
- KNOWN_SHARED_DIRECTORIES &[&str] sessions etc
- Comment auth.lock guards shadow home's private auth.json.
- PRIVATE_ENTRY_NAMES HashSet auth.json auth.lock models_cache.json
- Comment Finder maintains metadata separately...
- SHADOW_LOCAL_ENTRY_NAMES HashSet log memories tmp .DS_Store
- Comment Shadow homes may create local runtime locks first; replace...
- REPLACEABLE_SHARED_RUNTIME_ENTRIES HashSet mcp-oauth-locks thread-writer-locks .sqlite-maintenance.lock
- resolveHomePath home &str value Option &str => String expanded value && trim length>0 ? expandHomePath value home : join home .codex resolve
- resolveCodexHomeLayout home homePathConfig Option &str shadowHomePathConfig &str => CodexHomeLayout mode direct authOverlay sharedHomePath effectiveHomePath continuationKey codex:home:sharedHomePath
- BUNDLED_MARKETPLACE openai-bundled
- quoteCliArg value String => String "${value.replace /["\\$`]/g \\$&}"
- codexHomeLaunchArgs layout &CodexHomeLayout launchArgs &str => String homePath effectiveHomePath if mode != authOverlay || homePath None return launchArgs source join homePath .tmp bundled-marketplaces BUNDLED_MARKETPLACE setting marketplaces.{BUNDLED}.source=JSON.stringify source override -c quoteCliArg setting User launch args come last so explicit source still wins. return launchArgs length>0 ? override + launchArgs : override
- CodexShadowHomeContext sharedHomePath effectiveHomePath
- CodexShadowHomeFileSystemError sharedHomePath effectiveHomePath operation path targetPath Option entryName Option cause message Codex shadow home filesystem operation '${operation}' failed for '${path}'${target to '${targetPath}'}.
- CodexShadowHomePathConflictError sharedHomePath effectiveHomePath message Codex shadow home path '${effectiveHomePath}' must be different from the shared home path '${sharedHomePath}'.
- CodexShadowHomeEntryConflictError sharedHomePath effectiveHomePath entryName linkPath targetPath message Cannot create Codex shadow home entry '${entryName}' because '${linkPath}' already exists and is not a symlink.
- CodexShadowHomePrivateEntrySymlinkError sharedHomePath effectiveHomePath entryName path message Codex shadow home private entry '${entryName}' at '${path}' must be a real file, not a symlink.
- CodexShadowHomeError enum FileSystem PathConflict EntryConflict PrivateEntrySymlink
- LinkState Missing NotSymlink Symlink target String
- isNotSymlinkError error PlatformError => bool code EINVAL
- readLinkState fileSystem sharedHomePath effectiveHomePath entryName linkPath => Result LinkState Error fileSystem.readLink linkPath map Symlink target catch NotFound Missing isNotSymlinkError NotSymlink else FileSystemError operation readLink path linkPath entryName cause
- removePrivateSymlink fileSystem sharedHomePath effectiveHomePath entryName => void Path privatePath join effectiveHomePath entryName state readLinkState linkPath privatePath if Symlink remove privatePath catch FileSystemError operation remove path privatePath entryName cause
- ensureSymlink fileSystem sharedHomePath effectiveHomePath entryName => void Path target join sharedHomePath entryName link join effectiveHomePath entryName state readLinkState linkPath link createLink symlink target link catch FileSystemError operation symlink path link targetPath target entryName cause if NotSymlink if !REPLACEABLE_SHARED_RUNTIME_ENTRIES contains entryName return EntryConflictError sharedHomePath effectiveHomePath entryName linkPath link targetPath target if entryName thread-writer-locks lockNames readDirectory link catch FileSystemError operation readDirectory path link entryName cause // Codex deletes a thread lock on release, so one that is left may still guard a live writer. Keep the local directory until a later setup finds none. if lockNames some endsWith .lock && != .coordination.lock return logWarning Codex shadow home still has thread writer locks; it will share them on a later setup. path link fileSystem.remove link recursive true catch FileSystemError operation remove path link entryName cause return createLink if Missing return createLink resolvedExisting resolve dirname link target if resolvedExisting != target remove link catch FileSystemError operation remove path link entryName cause createLink

## Files: rust/crates/ortresd/src/provider/drivers/codex_home_layout/mod.rs and mod line in lib.rs/main.rs provider { drivers { codex_home_layout } }

## Self-check strings
- sessions, archived_sessions, sqlite, shell_snapshots, worktrees, skills, plugins, cache, logs, mcp-oauth-locks, thread-writer-locks exact KNOWN_SHARED_DIRECTORIES
- auth.json, auth.lock, models_cache.json exact PRIVATE_ENTRY_NAMES
- log, memories, tmp, .DS_Store exact SHADOW_LOCAL_ENTRY_NAMES
- mcp-oauth-locks, thread-writer-locks, .sqlite-maintenance.lock exact REPLACEABLE_SHARED_RUNTIME_ENTRIES
- openai-bundled exact BUNDLED_MARKETPLACE
- Codex shadow home filesystem operation '${operation}' failed for '${path}'${target}. exact message
- Codex shadow home path '${effectiveHomePath}' must be different from the shared home path '${sharedHomePath}'. exact
- Cannot create Codex shadow home entry '${entryName}' because '${linkPath}' already exists and is not a symlink. exact
- Codex shadow home private entry '${entryName}' at '${path}' must be a real file, not a symlink. exact
- Codex deletes a thread lock on release, so one that is left may still guard a live writer. Keep the local directory until a later setup finds none. exact comment
- Codex shadow home still has thread writer locks; it will share them on a later setup. exact warning
- Codex accepts bundled plugins only from this path under CODEX_HOME. The shared config names the original home, so shadow homes must override it through their .tmp link. exact comment
- User launch args come last so an explicit source still wins. exact comment
- auth.lock guards the shadow home's private auth.json. exact comment
- Finder maintains metadata separately for each directory, including shadow homes. exact comment
- Shadow homes may create local runtime locks first; replace them with shared links because they guard shared state. exact comment

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd -- codex_home_layout

## Branch per rules
feat/2051-codex-home-layout single issue only

## Note on worktree conflict
- Branch feat/2051-codex-home-layout originally used by worktree ortres-96a49ae5-01aa65029d930bb2 (this worktree), now we are on standard branch after deleting and renaming -2 to standard, no conflict now.

## Status READY not blocked docs-only
