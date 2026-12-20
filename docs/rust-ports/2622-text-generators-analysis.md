# X509 `apps/server/src/textGeneration/TextGenerators.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2622. Target: `rust/crates/ortresd/src/text_generation/text_generators.rs` (per issue convention one Rust file per TS file; confirm exact target when unblocked).

**Result: BLOCKED by open `Depends on` issues and unported text-generation/secret/settings services.** This branch is docs-only (`feat/2622-text-generators`); no Rust code is drafted. Selected as a free unclaimed issue after #2080 was already implemented in existing branch `feat/rust-x614-x611-native-bridge-elicitation-2082-2080` (commit `72e38a8fe`) and the issue's dependency state could not be re-read due GitHub API rate limit. Note: GitHub API rate limit also blocks fresh issue-body reads for #2622; dependency/declaration details below come from the current TS source, imports, and previously verified issue states.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2344 X644 `provider-core/server/textGenerationOperations.ts` | **Open / Backlog** (verified earlier) | `TextGenerationOperations.Runner`, `decodeJsonReply`, `withoutInvestigation` are not ported. |
| #2596 X1057 `apps/server/src/secrets/SecretCheck.ts` | **Open / Backlog** (verified earlier) | Needed by settings secret resolution path; not ported. |
| #1866 / #1859 / #1937 (text generator drivers / settingsSecretValue / SecretResolver; issue lists these as dependencies) | Not all verified closed in this turn; `ServerSettings`/`SecretResolver`/`requireSettingsSecret`/`SECRET_REDACTED` services are not present in Rust `ortresd` text path | `rust/crates/ortres-provider/src` has no `text_gen*` modules; `ortres-types` targeted search found no `ProviderInstanceId`, `TextGeneratorConfig`, `TextGeneratorModel`, `ListTextGeneratorModelsInput`, or `TextGeneratorError` structs (only other types with similar names may be generated elsewhere; verify/generate before porting). |
| Contracts imports | Missing/verify | `textGeneratorForSelection`, `TextGeneratorConfig`, `TextGeneratorModel`, `TextGeneratorError`, `TextGenerationError`, `ProviderInstanceId`, `ListTextGeneratorModelsInput/Result`; per rule use `ortres-types` generated types; do not copy local structs. |

Issue rule 1 blocks: current open deps (#2344, #2596) stop the port.

## Additional missing runtime/API surfaces

- **`TEXT_GENERATOR_DRIVERS` / `TextGeneratorConnection` / `TextGeneratorRequestError`** from `./textGeneratorDrivers.ts` (#1866 listed available): no Rust `text_generator_drivers` module found; `driver.generate(connection, model, prompt)` and `driver.listModels(connection)` are Effect services using `HttpClient`.
- **Effect services:** `ServerSettings.ServerSettingsService` (`getSettings`, `managedPolicy.limits.providers.allowedDrivers`), `SecretResolver.SecretResolver` (`requireSettingsSecret`), `HttpClient.HttpClient`/`FetchHttpClient`, `Ref.make/get/update` model cache, `Equal.equals(cached.config, config)` deep structural equality, `Layer.provide` layer wiring. Rust has no settings/secret/http service seam in this file's dependencies; `ortresd` has `reqwest` but not `HttpClient` trait/mocks; deep equality can be `PartialEq` on config struct if generated.
- **Module structure:** `TextGenerators` is a `Context.Service` class -> Rust struct with methods; `make` builds cached `Map<ProviderInstanceId, CachedModels>` behind `RwLock`/`Mutex`; `layer` constructs with injected settings/secrets/http/secret resolver; test uses fake settings/secrets/http (mocked model list pagination) and Effect fibers; `TextGenerators.test.ts` has 3 `it.effect` cases.
- **String/encoding note:** source line in disabled runner uses `Settings â†’ Providers.` in Windows console decoding of the file; read bytes/UTF-8 to preserve actual `→` (likely `Settings → Providers.`) exactly in Rust.

## Declarations in scope checklist

- `TextGenerators` service with:
  - `runner(id: ProviderInstanceId) -> Effect<Runner | undefined>`: read config (swallow errors -> undefined); undefined -> undefined; compute `generatorLabel`; if `!config.enabled` return runner that fails `TextGenerationError { operation: request.operation, detail: "${label} is off. Turn it on in Settings → Providers." }`; else `TextGenerationOperations.withoutInvestigation(label, runnerFor(config))`.
  - `listModels(input) -> Effect<ListTextGeneratorModelsResult, TextGeneratorError>`:
    - if `allowListed` (`settingsService.managedPolicy?.limits?.providers?.allowedDrivers !== undefined` before) -> fail `TextGeneratorRequestError { detail: "Your organization's provider policy turns off text generators." }`;
    - `saved = readConfig(input.id)` (readSettings error maps to `TextGeneratorRequestError { detail: "Couldn't read this environment's settings." }`);
    - config input override: `input.config` undefined -> saved; if `input.config.apiKey === SECRET_REDACTED`: use `input.config` with `apiKey = saved?.baseUrl === input.config.baseUrl ? saved.apiKey : ""`; else `input.config`; still undefined -> `TextGeneratorRequestError { detail: "That text generator no longer exists." }`;
    - `fresh = input.config !== undefined || input.test === true`; cached = map.get(input.id); if `!fresh && input.refresh !== true && cached !== undefined && deepEqual(cached.config, config)` return `{ models: cached.models }`;
    - `connection = connect(config)` (label = config.label || new URL(baseUrl).host || `"The model API"`; apiKey from `requireSettingsSecret(secrets, config.apiKey)` error -> `TextGeneratorRequestError { detail: cause.message, cause }`);
    - `models = driver.listModels(connection)` with HttpClient provided; errors map at outer `Effect.mapError` to `TextGeneratorError { detail }`;
    - if `input.test === true`: `model = input.model ?? (models.find(id matches /haiku|mini|flash|nano/i) ?? models[0])?.id`; undefined -> `TextGeneratorRequestError { detail: "${connection.label} lists no models to test with." }`; `driver.generate(connection, model, "Reply with OK.")`; return `{ models, testedModel: model }` without updating cache;
    - else cache `map.set(input.id, { config, models })` (new Map copy) and return `{ models }`;
    - outer map error -> `new TextGeneratorError({ detail: error.detail })`.
- `CachedModels { config: TextGeneratorConfig, models: ReadonlyArray<TextGeneratorModel> }` private interface.
- `generatorLabel(config)` private: config.label if truthy; else `new URL(config.baseUrl).host`; catch -> `"The model API"`.
- `make` / `layer`: layer provides `SecretResolverLayer.layer` and `FetchHttpClient.layer`; `runnerFor(config)` captures driver by `config.kind`, connects and maps errors to `TextGenerationError { operation: request.operation, detail: error.detail, cause: error }`, then `decodeJsonReply(request, label, text)`.

## Tests (required)

`apps/server/src/textGeneration/TextGenerators.test.ts` has **3 `it.effect` cases**:
1. `a turned-off text generator fails instead of calling its API` (:90) — disabled config yields failing runner with `TextGeneratorError` detail; no HTTP call.
2. `lists models once per config, following Anthropic pagination, until refreshed` (:105) — mocked HttpClient pagination, cache hit per identical config, refresh bypasses cache, returns model list.
3. `checks unsaved settings, keeping the saved key behind a redaction marker` (:153) — `SECRET_REDACTED` key uses saved key only when baseUrl matches, test mode picks model matching `/haiku|mini|flash|nano/i` (or first) and calls generate with `"Reply with OK."`, returns `testedModel`, cache untouched; error messages for policy/nonexistent/no models.

TS cases: 3, Rust cases: 0 (NOT DONE until dependencies/services exist).

## Blockers / questions

1. Wait for #2344, #2596, #1866 (`textGeneratorDrivers`), SecretResolver/settingsSecretValue/ServerSettings deps to merge and port; verify issue `Depends on` list from #2622 once GitHub API allows (currently rate-limited).
2. Generate/verify contract types in `ortres-types` (`ProviderInstanceId`, `TextGeneratorConfig`, `TextGeneratorModel`, `TextGeneratorError`, list result/input, `textGeneratorForSelection`, `OrchestrationV2ProviderFailure` already exists).
3. Define Rust service seam for settings/secrets/HttpClient/Ref cache/deep equality and Effect error mapping; tests need mocked HTTP pagination and secret resolver; `TextGenerators` layer wiring `SecretResolverLayer` + `FetchHttpClient`.
4. Branch `feat/2622-text-generators`; docs-only, no Rust code written; PR uses `Refs #2622`.

— Ortres
