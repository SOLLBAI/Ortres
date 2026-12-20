# 2265 X558 AcpRegistrySupport lines 1–301 analysis

Source: `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` (2286 lines; scope lines 1–301).
Target: `rust/crates/ortres-provider/src/provider_acp_registry/server_acp_registry_support/mod.rs`.

Note: #2250 X386 antigravityUsageReader was skipped because branch `feat/2250-antigravity-usage-reader` already exists (taken).

## Dependency status

| Dependency | Status | Notes |
|---|---|---|
| #1883 X557 AcpRegistryRuntimeCoordinator | Done/merged | PR #2990 |
| #1888 X575 extensionBinary | Done/merged | PR #3319 |
| #1889 X579 m3NativeAcp | Done/merged | PR #3287 |
| #1903 X621 ProviderHost | Done/merged | PR #3292 |
| #1906 X624 collectStreamText | Done/merged | PR #3169 |
| #1944 X794 HostProcess | Done/merged | — |
| #1953 X803 cliRelease | Done/merged | PR #3248 |
| #2120 X847 shell.ts 1–304 | Done/merged | PR #3184 |
| #2188 X848 shell.ts 305–604 | **open (In review)** | PR #3181 merged, closesIssue true, issue not closed |
| #2189 X849 shell.ts 605–926 | **open (In progress)** | PR #3186 closed not merged; PR #3200 merged closesIssue false |
| #2190 X850 shell.ts 927–1236 | Done/merged | — |
| #2191 X851 shell.ts 1237–1390 | **open (In review)** | PR #3189 merged, closesIssue true, issue not closed |

**Status: BLOCKED** by #2188, #2189, #2191 per the #967 rule. No Rust written.

Additional port gaps found while checking imports:
- `mergePathEntries` (shell.ts line 202, inside #2120 range) is not present in `rust/crates/ortres-shared/src/shell/` despite #2120 being closed.
- `resolveSpawnCommand` (shell.ts line 1168, inside #2190 range) is not present in the Rust shell module either.
- `rust/crates/ortres-shared/src/shell/mod.rs` declares only `pub mod resolve_command_path;`; the split part files (`windows_environment_value_command.rs`, `is_command_available.rs`, `command_resolution_cache_max_entries.rs`) exist on disk but are not wired into the module.

## Contract types check

`rust/crates/ortres-types/src/server.rs` already contains `AcpRegistryOperationError`, `AcpRegistryOperationErrorReason`, `AcpRegistryDistribution`, `AcpRegistryPrepareInput/Result`, `AcpRegistrySearchInput/Result`, `AcpRegistryManagedBinaryUninstallInput/Result`, `ACP_REGISTRY_MAX_AGENTS`, `Cline`/`CLINE_THINKING_LEVELS`, `TrimmedNonEmptyString` equivalents (verified by grep). No missing contract type noted for the in-scope schemas.

## Breakdown (when unblocked)

Declarations in lines 1–301 → Rust mapping:
- Constants: `ACP_REGISTRY_URL` (`https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`), `MAX_REGISTRY_BYTES` 1 MiB, `MAX_ARCHIVE_BYTES` 1 GiB, `MAX_COMMAND_OUTPUT_BYTES` 1 MiB, `MAX_COMMAND_ERROR_TAIL_CHARS` 1000, `MAX_ARCHIVE_LISTING_BYTES` 64 MiB, `MAX_PACKAGE_MANIFEST_BYTES` 1 MiB, `DEFAULT_SEARCH_LIMIT` 20, `REGISTRY_REQUEST_TIMEOUT` "30 seconds", `REGISTRY_SEARCH_MAX_AGE_MS` 300000, `ARCHIVE_REQUEST_TIMEOUT` "20 minutes", `PACKAGE_INSTALL_TIMEOUT` "20 minutes", `PACKAGE_QUERY_TIMEOUT` "30 seconds".
- Schema validators: `BoundedAgentId` (max 128, `/^[a-z0-9][a-z0-9._-]*$/u`), `BoundedName` (trimmed non-empty, max 160), `BoundedVersion` (trimmed non-empty, max 128, `/^[A-Za-z0-9][A-Za-z0-9._+-]*$/u`), `BoundedDescription` (1024), `BoundedMetadata` (256), `BoundedArgument` (1024), `PackageCommandName` (128, `/^[a-z0-9][a-z0-9._-]*$/iu`), `isPackageCommandName`.
- Runner packages: `EXACT_RUNNER_VERSION` regex string, `EXACT_NPX_PACKAGE`, `EXACT_UVX_PACKAGE`, `NpxPackage` (max 256 + exact-version filter message `"ACP Registry npx packages must include an exact version."`), `UvxPackage` (same with uvx message).
- `HttpsUrl`: max 2048; URL absolute check, `https:` protocol, no username/password; messages `"ACP Registry URLs must use HTTPS without embedded credentials."` and `"ACP Registry URLs must be valid absolute URLs."` (Rust URL parsing via `url` crate available in ortres-provider? check Cargo.toml — currently no `url` dependency; needs either ortres-shared re-export or dependency approval).
- Registry model structs: `AcpRegistryPackageDistributionFields` (args max 64 optional key, env record), `AcpRegistryNpxDistribution`, `AcpRegistryUvxDistribution`, `AcpRegistryBinaryTarget` (archive, cmd, optional sha256 `/^[a-f0-9]{64}$/iu`, args, env), `AcpRegistryAgent` (id, name, version, description, optional authors max 16, license max 128, website/repository/icon, distribution binary/npx/uvx), `AcpRegistryIndexEnvelope` (version + agents max `ACP_REGISTRY_MAX_AGENTS`), `AcpRegistryIndex`, optional-key semantics.
- Decoders/encoders: `decodeRegistryIndexEnvelope`, `decodeRegistryAgent` (Option), `decodeJson`, `decodeNpmPackageManifest`, `decodePackageInstallReceipt` (Option), `encodePackageInstallReceipt`, `decodeHttpsUrl`, `decodeBoundedAgentId`; package receipt fields `agentId`, `agentVersion`, `distribution` literal `npx|uvx`, `packageSpec`, `managerPath`, `binDirectory`, `executablePath`, optional `packageRoot`/`packageVersion`.
- Error/type: `AcpRegistryErrorReason` alias, `AcpRegistryError` (`reason`, `detail`, optional `cause`; message = detail), `toAcpRegistryOperationError`, `isAcpRegistryError`.
- Platform: `AcpRegistryPlatformTarget` 6-value union, `resolveAcpRegistryPlatformTarget(platform, architecture)` (darwin/linux/win32 + arm64→aarch64, x64→x86_64), `resolveAcpRegistryPlatformTargetCandidates` (windows-aarch64 → `["windows-aarch64","windows-x86_64"]`).
- Package specs: `ExactPackageSpec { name, version }`, `parseNpxPackageSpec` (lastIndexOf `@`, strip leading `v` case-insensitive), `parseUvxPackageSpec` (prefer lastIndexOf `==`, else `@`, strip leading `v`), `packageManagerFor` (`npx`→`"npm"`, `uvx`→`"uv"`).

## Tests

`packages/provider-acp-registry/src/server/AcpRegistrySupport.test.ts` has **39 cases** (distribution selection, local command/executable resolution, Command Code configs, missing/non-executable errors, overrides, managed npm/uv installs, Windows PATH/prefix, error tail truncation, managed binary cache, Antigravity temp dir, contained `..`-prefixed binary, version-bump cache, tar archive with root entry, search ranking/caching/retry/filter, invalid agents, unpinned recipes, wrong-runner package syntax, SHA-256, fallback cache, unsafe command paths, disk inspection/corrupt cache/effective env, executable cache checks, uninstall while prepared/waiting, concurrent download resolve, reserve prepared binary, managed binary directories). None ported (blocked); TS cases: 39, Rust cases: 0.

## Verify (after port)

```
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-provider
```
