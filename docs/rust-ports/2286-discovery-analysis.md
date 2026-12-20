# 2286 X903 discovery 1-343 analysis (refs #2286)

## Status
BLOCKED:
- #1944 X794 HostProcess CLOSED READY
- #2120 X847 shell 1-304 CLOSED READY (SpawnExecutableResolution, Platform, Environment)
- #2188 X848 shell 305-604 OPEN BLOCKED - contains shell parsing utilities needed for probeEnv etc
- #2189 X849 shell 605-926 OPEN BLOCKED - contains additional shell helpers
- #2190 X850 shell 927-1236 CLOSED READY
- #2191 X851 shell 1237-1390 OPEN BLOCKED

So 3 of 6 deps still OPEN => BLOCKED per issue rules.

## Declarations in scope 1-343
- SourceControlAuthProbeInput stdout stderr exitCode (from SourceControlHost SourceControlProcessOutput exitCode)
- SourceControlUnknownRemoteRefinementInput cwd context auth
- SourceControlDiscoverySpecBase kind label installHint
- SourceControlCliDiscoverySpec type cli executable versionArgs authArgs authRetryArgs? (env) => Array args, probeEnv? (args env) => Record string, remoteRefinementArgs? (context) => Array string, probeTimeoutMs? number, parseAuth (input) => SourceControlProviderAuth, refineUnknownRemote? (input) => SourceControlProviderInfo | null | undefined
- SourceControlApiDiscoverySpec type api probeAuth Effect SourceControlProviderAuth never
- SourceControlManagedCliDiscoverySpec type managed-cli probe (cwd) => Effect DiscoveryItem, refineUnknownRemote (cwd context) => Effect SourceControlProviderInfo | null YieldableError comment Null includes missing CLIs Failure means unknown must not be cached
- SourceControlProviderDiscoverySpec union cli managed-cli api
- SourceControlCliRemoteRefinementSpec = CliDiscoverySpec & refineUnknownRemote NonNullable
- DEFAULT_PROBE_TIMEOUT_MS 5000
- API_PROBE_TIMEOUT "3 seconds" An API host that stalls must not hold whole discovery answer behind it
- probeTimeoutMs spec => spec.probeTimeoutMs ?? DEFAULT_PROBE_TIMEOUT_MS
- DiscoveryProbeResult kind label executable status available missing version Option string installHint detail Option string
- firstNonEmptyLine text string => Option string NodeUtil.stripVTControlCharacters split /\r?\n/ map trim find length>0 return none/some
- detailFromCause cause unknown if Error && message trim length>0 some trim else none
- authAccount account string|undefined trim undefined or length 0 none else some trimmed
- authHost host string|undefined same
- authDetail detail string|undefined same
- providerAuth input {status account? host? detail? avatarUrl?} => SourceControlProviderAuth status account authAccount host authHost detail authDetail avatarUrl trim undefined or length 0 {} else {avatarUrl}
- unknownAuth detail? => providerAuth status unknown detail
- combinedAuthOutput input stdout stderr parts array for entry of [stdout stderr] if trim length>0 push entry join \n
- sanitizedAuthLines text string => ReadonlyArray string lines array for entry split \r?\n line trim length 0 continue if /^[-\s]*token(?:\s+scopes?)?:/iu test line continue push line return lines
- firstSafeAuthLine text string|undefined return sanitizedAuthLines(text)[0]
- parseCliHost text string|undefined sanitizedAuthLines map line replace /^[^a-z0-9]+/iu "" find /^[a-z0-9][a-z0-9.-]*(?::\d+)?$/iu
- matchFirst text patterns RegExp[] string|undefined for pattern of patterns match pattern.exec text value match?.[1]?.trim() if value && length>0 return value return undefined
- isCliRemoteRefinementSpec spec is CliRemoteRefinementSpec type cli && refineUnknownRemote != undefined
- isVcsProcessTimeoutError is VcsProcessTimeoutError
- isVcsProcessExitError is VcsProcessExitError
- isExecutableOnPath Effect.fnUntraced executable string => bool SpawnExecutableResolution Platform Environment promise resolveExecutable executable platform env path !== undefined
- probeCli input spec process cwd => Effect DiscoveryProbeResult process.run operation source-control.discovery.probe command spec.executable args versionArgs cwd timeoutMs probeTimeoutMs maxOutputBytes 8000 appendTruncationMarker true map result => kind label executable status available version Option.orElse firstNonEmptyLine stdout () => firstNonEmptyLine stderr installHint spec.installHint detail none, catch cause => gen return kind label executable status missing version none installHint yield* failedProbeHint spec cause detail detailFromCause cause
- probeSourceControlProvider input spec process cwd => Effect DiscoveryItem if managed-cli return probe cwd if api return probeAuth pipe timeoutOption API_PROBE_TIMEOUT map getOrElse unknownAuth The hosting service did not answer in time. Refresh to try again. map auth => kind label status available version none installHint detail none auth, else spec = input.spec runAuth args env => process.run operation source-control.discovery.auth command executable args cwd env probeEnv ? env probeEnv args env : {} allowNonZeroExit true timeoutMs probeTimeoutMs maxOutputBytes 8000 appendTruncationMarker true map parseAuth catch cause => succeed unknownAuth getOrUndefined detailFromCause cause, auth Effect.gen environment HostProcess.Environment first runAuth authArgs environment if status != unauthenticated return first for retryArgs of authRetryArgs?(environment) ?? [] retry runAuth retryArgs environment if retry status authenticated return retry return first, A CLI that is not installed is never spawned and auth waits until version probe answers: return isExecutableOnPath executable pipe flatMap found ? probeCli spec process cwd : succeed kind label executable status missing version none installHint spec.installHint detail none, flatMap item status available ? map auth auth => {...item auth} : succeed {...item auth unknownAuth item.installHint}
- Up to 343 lines, remainder 344-476 includes isMissingExecutable, failedProbeHint, resolveRefinementArgs, refineUnknownRemote etc not in scope for this part.

## Tests: No TS test, write branch tests from own branches per issue

## Rust plan when unblocked
File rust/crates/ortresd/src/forge/source_control_core/server_discovery/mod.rs:
- This TS file is split into parts that run in parallel, part 1 mod.rs holds shared types and mod lines – use what part 1 defines; do not redefine it.
- Need shared types: SourceControlAuthProbeInput, UnknownRemoteRefinementInput, DiscoverySpecBase, CliDiscoverySpec, ApiDiscoverySpec, ManagedCliDiscoverySpec, ProviderDiscoverySpec, CliRemoteRefinementSpec, const DEFAULT_PROBE_TIMEOUT_MS 5000, API_PROBE_TIMEOUT "3 seconds", probeTimeoutMs fn, DiscoveryProbeResult, etc functions firstNonEmptyLine (stripVTControlCharacters via regex for \x1b etc? NodeUtil.stripVTControlCharacters removes ANSI?), detailFromCause, authAccount authHost authDetail, providerAuth avatarUrl trim, unknownAuth, combinedAuthOutput, sanitizedAuthLines token scopes filter /^[-\s]*token(?:\s+scopes?)?:/iu, firstSafeAuthLine, parseCliHost replace /^[^a-z0-9]+/iu, matchFirst patterns Vec Regex, isCliRemoteRefinementSpec, isExecutableOnPath (SpawnExecutableResolution), probeCli, probeSourceControlProvider.
- Dependencies: HostProcess Platform Environment (already CLOSED), shell SpawnExecutableResolution (needs #2188 etc for probeEnv etc but base parts already CLOSED for 1-304)
- Use Effect -> async fn returning Result, PlatformError -> std errors, Option -> Option, stripVTControlCharacters -> need ansi stripping crate or regex \u001b\[[0-9;]*m etc
- Verification: cargo fmt --check, cargo clippy --workspace -- -D warnings, cargo test -p ortresd

## Files allowed
- rust/crates/ortresd/src/forge/source_control_core/server_discovery/mod.rs and mod line in lib.rs/main.rs
- Only after #2188 #2189 #2191 merged

## Self-check for BLOCKED doc
- Note blocked by shell issues #2188/#2189/#2191 which contain probeEnv, remoteRefinementArgs, SpawnExecutableResolution extended etc
- No invented names, only listed declarations
- Strings: "3 seconds", "The hosting service did not answer in time. Refresh to try again.", "available" "missing", "source-control.discovery.probe", "source-control.discovery.auth", etc exact
- Only docs file created, no Rust file, respecting BLOCKED rule
