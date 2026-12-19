# #2265 X558 AcpRegistrySupport lines 1–301 — dependency analysis (BLOCKED, docs only)

Source: `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` lines 1–301 of 2286.
Target per issue: `rust/crates/ortres-provider/src/provider_acp_registry/server_acp_registry_support/mod.rs`
(manager note named `rust/crates/ortres-provider-acp-registry/src/acp_registry_support.rs`, but that crate does not exist; the issue's file path is authoritative).

## Dependency check

Closed and present on `origin/main` `60bb93274`:
- #1883 `server_acp_registry_runtime_coordinator.rs` ✅
- #1888 `server_extension_binary.rs` ✅
- #1889 `server_m3_native_acp.rs` ✅
- #1903 `provider_core/server_provider_host.rs` ✅
- #1906 `provider_core/server_collect_stream_text.rs` ✅
- #1944 `host_process.rs` ✅
- #1953 `shared/cli_release.rs` ✅
- #2120 shell.ts part 1 (shell module exists) ✅
- #2190 shell.ts part 4 (shell module exists) ✅

Still OPEN (hard blockers per issue step 1):
- #2188 X848 `packages/shared/src/shell.ts` lines 305–604 — OPEN.
- #2189 X849 `packages/shared/src/shell.ts` lines 605–926 — OPEN.
- #2191 X851 `packages/shared/src/shell.ts` lines 1237–1390 — OPEN.
- Imported helpers `mergePathEntries` and `resolveSpawnCommand` from `@ortres/shared/shell` are not exported in `rust/crates/ortres-shared/src/shell/mod.rs` (only `command_resolution_cache_max_entries`, `is_command_available`, `resolve_command_path`, `windows_environment_value_command`, and `SpawnExecutableResolution` struct exist; `rg merge_path_entries|resolve_spawn_command` = 0).

Conclusion: BLOCKED. Docs only, no Rust files added, #2265 stays open.

## Breakdown / checklist for lines 1–301

Constants (lines 75–95):
- `ACP_REGISTRY_URL = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json"`
- `MAX_REGISTRY_BYTES = 1024 * 1024`
- `MAX_ARCHIVE_BYTES = 1024 * 1024 * 1024`
- `MAX_COMMAND_OUTPUT_BYTES = 1024 * 1024`
- `MAX_COMMAND_ERROR_TAIL_CHARS = 1_000`
- `MAX_ARCHIVE_LISTING_BYTES = 64 * 1024 * 1024`
- `MAX_PACKAGE_MANIFEST_BYTES = 1024 * 1024`
- `DEFAULT_SEARCH_LIMIT = 20`
- `REGISTRY_REQUEST_TIMEOUT = "30 seconds"`
- `REGISTRY_SEARCH_MAX_AGE_MS = 5 * 60 * 1_000`
- `ARCHIVE_REQUEST_TIMEOUT = "20 minutes"`
- `PACKAGE_INSTALL_TIMEOUT = "20 minutes"`
- `PACKAGE_QUERY_TIMEOUT = "30 seconds"`

Schema validators (lines 97–151), all implemented via serde JSON + validation helpers (match Effect Schema constraints and exact filter messages):
- `BoundedAgentId`: string max 128, pattern `^[a-z0-9][a-z0-9._-]*$`.
- `BoundedName`: trimmed non-empty max 160.
- `BoundedVersion`: trimmed non-empty max 128, pattern `^[A-Za-z0-9][A-Za-z0-9._+-]*$` (blocks `.`/`..` path traversal).
- `BoundedDescription`: string max 1024; `BoundedMetadata` max 256; `BoundedArgument` max 1024.
- `PackageCommandName`: string max 128, pattern `^[a-z0-9][a-z0-9._-]*$` case-insensitive; `isPackageCommandName`.
- `EXACT_RUNNER_VERSION = "v?[0-9]+\\.[0-9]+\\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\\+[0-9A-Za-z.-]+)?"`.
- `EXACT_NPX_PACKAGE = ^(?:@[^/@\s]+/[^@\s]+|[a-z0-9][a-z0-9._-]*)@<version>$` (case-insensitive).
- `EXACT_UVX_PACKAGE = ^[a-z0-9][a-z0-9._-]*(?:@|==)<version>$` (case-insensitive).
- `NpxPackage`: string max 256 + filter message `"ACP Registry npx packages must include an exact version."`.
- `UvxPackage`: string max 256 + filter message `"ACP Registry uvx packages must include an exact version."`.
- `HttpsUrl`: string max 2048; URL parse validation: protocol `https:` with empty username/password, else `"ACP Registry URLs must use HTTPS without embedded credentials."`; parse failure `"ACP Registry URLs must be valid absolute URLs."` (use `url::Url`, already in ortres-shared deps).
- `url` validator wrapper for the URL helper.
- `AcpRegistryPackageDistributionFields`: optional `args` max 64 of `BoundedArgument`, optional `env` record `BoundedMetadata -> BoundedArgument`.
- `AcpRegistryNpxDistribution`: `{ package: NpxPackage, ...distributionFields }`; `AcpRegistryUvxDistribution` analogous with `UvxPackage` (line 154; check issue scope boundary).

Additional declarations in lines 155–301 (present in same TS part even if declaration scanner cut at 301):
- `AcpRegistryBinaryTarget { archive: HttpsUrl, cmd: BoundedArgument, sha256?: ^[a-f0-9]{64}$i, args?, env? }`.
- `AcpRegistryAgent { id: BoundedAgentId, name: BoundedName, version: BoundedVersion, description: BoundedDescription, authors? max16, license? max128, website?/repository?/icon? HttpsUrl, distribution: { binary?: Record<string, BinaryTarget>, npx?: NpxDistribution, uvx?: UvxDistribution } }`.
- `NpmPackageManifest { name: String, version: String, bin: BoundedArgument | Record<PackageCommandName, BoundedArgument> }`.
- `AcpRegistryPackageInstallReceipt` + encode/decode helpers.
- `AcpRegistryIndexEnvelope { version: BoundedVersion, agents: Array<unknown> max ACP_REGISTRY_MAX_AGENTS }`; `AcpRegistryIndex { version, agents }`.
- `AcpRegistryErrorReason` alias of contracts `AcpRegistryOperationErrorReason`.
- `AcpRegistryError` tagged error `{ reason, detail, cause? }` message = detail;
  `toAcpRegistryOperationError` maps reason/message/cause; `isAcpRegistryError`.
- `AcpRegistryPlatformTarget` union (`darwin-aarch64`, `darwin-x86_64`, `linux-aarch64`,
  `linux-x86_64`, `windows-aarch64`, `windows-x86_64`);
  `resolveAcpRegistryPlatformTarget(platform, architecture)` (darwin/linux/win32,
  arm64->aarch64, x64->x86_64, else undefined);
  `resolveAcpRegistryPlatformTargetCandidates` (windows-aarch64 -> [windows-aarch64,
  windows-x86_64]).
- `ExactPackageSpec { name, version }`, `parseNpxPackageSpec` (lastIndexOf `@`, strip
  leading v case-insensitive), `parseUvxPackageSpec` (lastIndexOf `==` else `@`, strip
  leading v), `packageManagerFor` (npx->npm, uvx->uv else undefined),
  `packageCommandCandidates(agent, packageName)` (set of agent.id, unscoped package,
  unscoped without `-acp`, filtered by isPackageCommandName; line 280-301 start).

Tests: `AcpRegistrySupport.test.ts` has 46 test cases across the whole source; port
relevant cases for lines 1–301 once `shell` #2188/#2189/#2191 land (schema bounds,
package-name/version filters, HTTPS URL credentials/protocol errors, platform target
resolution, package spec parsing, command candidates, error conversion).

## Branch

- Branch: `docs/2265-acp-registry-support-analysis` (docs only because blocked).
- File: `docs/rust-ports/2265-acp-registry-support-analysis.md`.
