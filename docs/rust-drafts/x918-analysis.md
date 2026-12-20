# X918 #2131 ForgejoCli.ts lines 1-494 light analysis (refs #2131)

## Status
BLOCKED by #1906 X624 collectStreamText, #1944 X794 HostProcess, #1991 X899 SourceControlHost

## File 834 lines, this task lines 1-494
Declarations: API_MAX_OUTPUT_BYTES 16*1024*1024, encodeApiBody, ForgejoCliError, GtAuthStatusRowSchema, ForgejoLogin, parseForgejoLogins, decoded, ForgejoKeysSchema, parseForgejoKeys, forgejoKeysPaths, ForgejoRepositoryInput, ForgejoRepository, ForgejoApiInput, ForgejoCli (service with execute, listLogins?, getAccount?, resolveRepository, api), parseForgejoRemote, url, ssh, matchForgejoLogin, matches, depth, deepest, ForgejoKeysConfig, make, fileSystem, httpClient, authLock, authenticated, execute, readKeys, exists

## Behavior 1-494:
- Const API_MAX_OUTPUT 16MiB (Gitea list page 50 PRs cap 1MB comment)
- encodeApiBody = Schema.encodeEffect(jsonString Unknown)
- ForgejoCliError TaggedError with command fj|gt, cwd, detail, userFacing, reason missing-cli|authentication|forbidden|not-found|rate-limit|invalid-response, httpStatus optional, cause defect
- GtAuthStatusRowSchema struct host user active credential_available optional verified NullOr Bool optional error NullOr String
- ForgejoLogin interface name url ssh_host? valid? error? user default bool
- parseForgejoLogins raw string JSON array decode via decodeJsonResult Array Schema: return [] if failure, else map rows to name=user@host if user else host, url=host, user, default=active, valid = (credential_available ?? true) && (verified ?? true), error if present
- ForgejoKeysSchema hosts Record<string {type Application|OAuth, token String}>, aliases optional Record<string,string>
- parseForgejoKeys = decodeJsonResult Schema
- forgejoKeysPaths(platform, home, dataHome?, appData?): darwin -> home/Library/Application Support/{forgejo-cli,Cyborus}.forgejo-cli/keys.json (2 orgs), win32 -> appData||home/AppData/Roaming joined win32 + {org}/forgejo-cli/data/keys.json, else linux -> dataHome if absolute else home/.local/share/forgejo-cli/keys.json single entry
- Repository Input cwd context repository reference host optional
- ForgejoRepository command? login user? repository baseUrl
- ForgejoApiInput extends repo + path method GET POST etc body unknown
- ForgejoCli Context Service "@ortres/source-control-forgejo/server/ForgejoCli"
- parseForgejoRemote value: if https?|ssh:// try URL, host lower, hostname lower, ssh proto===ssh:, path pathname trimmed /^\/+|\/+$/ + .git removal; else SCP regex ^(?:[^@/]+@)?([^:/]+):([^/].*) -> host lower, ssh true, path strip .git; null otherwise
- matchForgejoLogin(logins, remote, requestedHost?, hostOnly false):
  - dedup via Map name->login filtering: url parseable, if requestedHost matches host lower, if remote.ssh check ssh_host == host/hostname or url hostname == remote hostname else host == remote.host and (hostOnly && !remote.path || !url.path || remote.path==url.path || startsWith url.path+/)
  - if !ssh && path -> depth = parseRemote(login.url)?.path.length ??0, deepest max, filter depth deepest
  - return if single match => match else if same url set => find default else undefined
- ForgejoKeysConfig Config.all XDG_DATA_HOME optional, APPDATA optional
- make Effect.gen:
  - suspend Config decode orDie
  - get SourceControlHost.process, FileSystem, HttpClient, Semaphore 1 authLock
  - authenticated Map<string,{token,time}>
  - execute input command cwd args stdin timeout maxBytes allowNonZero -> process.run operation ForgejoCli.execute command default gt timeout 30s, mapError to ForgejoCliError with reason missing-cli if spawn error else authentication if exit auth else detail messages Install Forgejo CLI (fj 0.6+) or Gitea CLI etc
  - readKeys cwd: iterate forgejoKeysPaths(platform via HostProcess.Platform, home via HomeDirectory, dataHome, appData) -> exists check, readFileString, decode, failure -> throw auth invalid storage, return success, else empty {hosts:{}, aliases:{}} after loop

Remaining lines 495-834 later part (requestFj, authenticateFj, listLogins with fj vs gt, getAccount, resolveTarget remote resolution, api with redirect 5 hops, status handling etc) belong to other X parts but design understood.

## Rust plan mod.rs:
- Split as spec says this folder holds shared types and mod lines
- Types: ForgejoLogin, ForgejoRepository etc serde
- Error mapping, constants "fj","gt", 16*1024*1024
- Keys paths logic with platform detection (needs HostProcess #1944)
- parse_remote logic exact string handling lowercasing

## Tests: no TS test, write branch tests from constants/messages

## Verify:
cd rust; cargo fmt --check; cargo clippy --workspace -D warnings; cargo test -p ortresd

## Blocked: #1906 collectStreamText needed for collectUint8StreamText, #1944 Platform HomeDirectory, #1991 SourceControlHost process.run
