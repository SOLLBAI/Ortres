# 2058 X425 codexModelCatalog analysis (refs #2058)

## Status
- #1901 X623 providerCore ModelCatalog CLOSED READY (CatalogMatching, ProviderCatalog, applyModelCatalog, etc)

READY unblocked.

## Declarations in scope 51 lines provider/codexModelCatalog.ts
- CODEX_MATCHING CatalogMatching {family codexModelFamily}
- CodexModelAdapter Struct codex optional Struct minVersion optional TrimmedNonEmptyString
- decodeCodexModelAdapter decodeUnknownOption CodexModelAdapter
- Comment Codex catalogs omit models released after the installed CLI.
- codexUpdateRequiredModels catalog ProviderCatalog | undefined draft ServerProviderDraft => ReadonlyArray ServerProviderUpdateRequiredModel version draft.version?.replace /^v/ "" if !catalog || !version || parseSemver version === null return [] discovered Set draft.models.map model => codexModelFamily model.slug return catalog.models.flatMap entry if entry.status !== current || discovered.has codexModelFamily entry.slug return [] minVersion Option.getOrUndefined decodeCodexModelAdapter entry.adapter ?? {} ?.codex?.minVersion if !minVersion || parseSemver minVersion === null return [] if compareSemverVersions version minVersion >=0 return [] return [{slug entry.slug name entry.name ...(entry.badge ? {badge entry.badge} : {}) minVersion}]
- applyCodexModelCatalog draft ServerProviderDraft catalog ProviderCatalog | undefined => ServerProviderDraft updateRequiredModels codexUpdateRequiredModels catalog draft return ...applyModelCatalog draft catalog CODEX_MATCHING ...(updateRequiredModels.length>0 ? {updateRequiredModels} : {})

## Tests
codexModelCatalog.test.ts: port every case – tests for names current models that need newer Codex and missing from discovery (assert gpt-next badge new minVersion 1.2.0 and 4 cases undefined), classifies qualified Codex families without changing wire ids (openai.gpt-test isLegacy false etc).

## Rust plan
- File rust/crates/ortresd/src/provider/codex_model_catalog.rs
- CatalogMatching family String
- CODEX_MATCHING const placeholder codex_matching fn returns codex
- CodexAdapterInner min_version Option String rename minVersion
- CodexModelAdapter codex Option CodexAdapterInner
- decode_codex_model_adapter Value => Option CodexModelAdapter from_value
- ProviderCatalogModel slug name status badge Option capabilities Option adapter Option profile_adapter Option
- ProviderCatalog default_chat_model Option String models Vec ProviderCatalogModel
- ServerProviderModel slug name is_custom bool is_legacy Option bool capabilities Option Value
- ServerProviderDraft version Option String models Vec ServerProviderModel
- ServerProviderUpdateRequiredModel slug name badge Option min_version String
- trim_v_prefix v prefix trim start matches v trim, parse_semver split . 3 parts parse u64, compare_semver_versions -1 0 1
- codex_model_family slug &str => String rsplit . last or whole slug
- codex_update_required_models catalog Option &ProviderCatalog draft &ServerProviderDraft => Vec UpdateRequiredModel version_raw trim_v_prefix version Option trim empty parse null return [] if catalog None return [] discovered HashSet family lowercased draft.models map family lowercased result Vec loop status current discovered contains family lower skip decode adapter min_version present trim parse null skip compare >=0 skip push slug name badge min_version
- apply_codex_model_catalog draft ServerProviderDraft catalog Option &ProviderCatalog => AppliedDraft draft update_required_models Option Vec if empty None else Some

## Files
- rust/crates/ortresd/src/provider/codex_model_catalog.rs and mod line in lib.rs/main.rs provider { codex_model_catalog }

## Self-check strings
- Codex catalogs omit models released after the installed CLI. exact comment
- family exact field for CatalogMatching
- minVersion exact rename minVersion

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd -- codex_model_catalog

## Branch per rules
feat/2058-codex-model-catalog single issue only
