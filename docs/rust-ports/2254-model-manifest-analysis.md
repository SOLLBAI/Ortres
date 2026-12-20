# #2254 X396 ModelManifest — dependency analysis (BLOCKED, docs only)

Source: `apps/server/src/provider/ModelManifest.ts` (191 lines).
Target per issue: `rust/crates/ortresd/src/provider/model_manifest.rs`.

## Dependency check

Ready on `origin/main` `60bb93274`:
- #2894 (X426 `providerCompatibility.ts`, CLOSED): `rust/crates/ortresd/src/provider/provider_compatibility.rs` exists with `ProviderCompatibilityPolicy`, `compile_pattern`, `resolve_provider_compatibility`, `is_valid_policy`. ✅
- #1901 (X619 `ModelCatalog.ts`, CLOSED): `rust/crates/ortres-provider/src/provider_core/server_model_catalog.rs` exists with `ProviderCatalog`, `ProviderCatalogModel`, `catalog_server_model`, `classify_catalog_models`, `apply_catalog_default`, `apply_model_catalog`, and a marker `struct ModelCatalog`. ✅ (pure helpers only)

Blocking gaps found while reading imports:
1. `ClaudeModelManifest.ts` — issue says "covered by #1218", but there is no Rust port of `hasValidClaudeManifestAdapters` / `ClaudeProfileAdapterSchema` / `ClaudeModelAdapterSchema` (`rg` count 0 for `has_valid_claude`, `ClaudeProfileAdapter`, `ClaudeModelAdapter` under `rust/`). `ModelManifestSchema` needs the `hasValidClaudeManifestAdapters` filter, so `ModelManifestSchema`, `BUNDLED_MODEL_MANIFEST`, and `ModelManifestData` validation cannot be completed without this missing import port.
2. `ModelCatalog` service layer — Rust `server_model_catalog.rs` defines only a marker `pub struct ModelCatalog;` (with comment "methods are effectful and not ported here"). `ModelManifest.layerModelCatalog` / `layerTest` construct the `ModelCatalog` service with `current`, `bundled`, `refreshInBackground`; those service method shapes are missing, so the layer implementations cannot be ported faithfully yet.
3. `providerCompatibility.ts` default version mismatch — TS `resolveProviderCompatibility(policies, driver, version, t3CodeVersion = packageJson.version)` default is used by `ModelManifest.providerCompatibility(manifest, driver, version)` (3 args). Rust port requires a 4th explicit `t3_code_version: &str` argument and does not expose the packaged version default; decide the Rust source of the app version before wiring `providerCompatibility`.
4. Bundled manifest JSON — `apps/server/src/provider/model-manifest.json` is 30,214 bytes and TS imports it with JSON loader; Rust port would need an `include_str!`/embedded JSON path (relative to TS tree) plus the missing Claude adapter validation filter above, and `BUNDLED_MODEL_MANIFEST` is decoded at module load in TS (`decodeUnknownSync`).

Conclusion: BLOCKED on missing `ClaudeModelManifest` Rust port and `ModelCatalog` service methods (plus version-default decision). No Rust file added; branch is docs-only.

## Port breakdown / checklist when unblocked

Constants and schemas:
- `MODEL_NEW_BADGE_DURATION_MS = 7 * 24 * 60 * 60 * 1000`.
- `ManifestModelStatus`: `"current" | "legacy"` (serde rename lowercase).
- `ManifestModelProfile { capabilities?: ModelCapabilities, adapter?: unknown }`
  (use `serde_json::Value` for capabilities/adapter until contract/generated type is wired;
  `provider_options::ModelCapabilities` exists but TS contract `ModelCapabilities` may
  carry more fields — check generated `ortres-types`).
- `ManifestProviderModel`: `slug`, `name`, optional `shortName`, `subProvider`,
  `aliases`, `status`, optional `releasedAt` string, optional `profile`, optional
  `adapter: unknown`.
- `ManifestProviderCatalog`: optional `defaults { chat? }`, `profiles: Record<string,
  ManifestModelProfile>`, `models: Vec<ManifestProviderModel>`.
- `ModelManifestEnvelopeSchema`: `version: 1`, optional `updatedAt`, optional
  `compatibility: Vec<ProviderCompatibilityPolicy>`, `currentModels: Record<string,
  Vec<String>>`, optional `providers: Record<string, ManifestProviderCatalog>`.
- `has_valid_provider_catalog_references`: for every provider catalog: reject duplicate
  model slugs; reject model whose `profile` is set but not present in `catalog.profiles`;
  reject `defaults.chat` when not in seen slugs.
- `ModelManifestSchema`: envelope + provider catalog reference filter + Claude adapter
  filter (blocked, see above).
- `ModelManifestData` = validated manifest type; `BUNDLED_MODEL_MANIFEST` decoded from
  embedded `model-manifest.json`.

Functions:
- `provider_compatibility(manifest, driver, version)`:
  `resolve_provider_compatibility(manifest.compatibility, driver, version, app_version)`
  else fallback to `BUNDLED_MODEL_MANIFEST.compatibility`; returns advisory option.
- `resolve_provider_catalog(manifest, driver_kind, now_ms)`:
  - `providers[driver_kind]` missing -> `None`.
  - for each model: duplicate slug -> `None`; missing referenced profile -> `None`;
    `releasedAtMs = releasedAt ? Date.parse(releasedAt) : NaN`;
    `showNewBadge = status == "current" && now_ms >= releasedAtMs && now_ms - releasedAtMs <
    MODEL_NEW_BADGE_DURATION_MS`; build `ProviderCatalogModel` with optional shortName,
    subProvider, aliases, badge `"new"` only when showNewBadge, status, capabilities
    `profile.capabilities ?? null`, adapter, profileAdapter `profile.adapter`.
  - `defaults.chat` set but slug absent -> `None`.
  - returns `{ models, defaultChatModel }`.
- `ModelManifest` service shape: `current`, `refresh`, `forceRefresh`,
  `refreshOnDemand`, `refreshInBackground`; `BundledOnlyModelManifest` returns bundled
  manifest for reads and void for background; `make` = bundled-only; `layer`,
  `layerBundledOnly`, `layerTest`, `layerModelCatalog` (maps current(driver) using clock
  now, bundled(driver), refreshInBackground).

Tests (`ModelManifest.test.ts`) — all cases to port once unblocked:
1. `resolveProviderCatalog` badge parameterized 7 rows: releasedAt 2026-01-01 at
   2026-01-01T00:00:00Z -> new; at 2026-01-07T23:59:59.999Z -> new; at
   2026-01-08T00:00:00Z -> undefined; at 2026-02-01 -> undefined; release 2026-01-02
   before now 2026-01-01 -> undefined; releasedAt undefined -> undefined; invalid ->
   undefined; legacy model with releasedAt=now -> undefined.
2. badge expiry when rereading cached manifest without refresh: releasedAt epoch
   `1970-01-01T00:00:00Z`; badge new at current time, undefined after TestClock +7 days;
   reads must not call refresh/forceRefresh/refreshOnDemand/refreshInBackground.
3. rejects invalid catalog references: duplicate slug, missing profile, missing
   defaultChat -> `resolveProviderCatalog` returns null.
4. service bundled-only behavior (`does not fetch when provider update checks are
   disabled`): `make.refresh` and `forceRefresh` equal `BUNDLED_MODEL_MANIFEST` and no
   HTTP fetch occurs (Rust bundled-only make returns constants; port as regression test
   that all read methods return BUNDLED and background no-ops).
5. invalid Claude adapter fixtures from test file (effortMap non-string, missing profile,
   duplicate slug, absent default model, invalid compatibility min/max ranges) should be
   covered when `ClaudeModelManifest` port lands and validates bundles.

## Files / branch

- Branch: `docs/2254-model-manifest-analysis` (docs only because blocked).
- File: `docs/rust-ports/2254-model-manifest-analysis.md`.
- No changes to `rust/` until blocked imports exist; comment #2254 with blocker evidence.
