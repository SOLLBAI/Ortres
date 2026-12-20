# X845 #2119 serverSettings.ts lines 1-300 light analysis (refs #2119)

## Status
BLOCKED by #1942 X1087 Array.ts + #1952 backgroundActivitySettings.ts
Lines 1-300 only, but full file 806 lines has many merges.

## Declarations scope lines 1-300:
isModelSelectionProviderEnabled, generator, instanceConfig, TEXT_GENERATION_FALLBACK_DRIVERS, fallbackTextGenerationModelSelection, policy, isLocal, threadDefault, selectionsFor, config, driverDefault, allCandidates, localCandidates, candidates, isConcreteLocalModel, localTextGenerationModelSelection, models, model, REASONING_OPTION_IDS Set ["thinking","effort","reasoningEffort"], withLowReasoningOption, descriptor, sameSelection, isImplicitTextGenerationSelection, chosen, defaultTextGenerationModel, isTextGenerationTargetUsable, provider, resolveSourceControlWriterModelSelection, selection

## Behavior deep dive:
- isModelSelectionProviderEnabled(settings, selection): textGeneratorForSelection -> enabled, else providerInstances[instanceId].config via resolveProviderInstanceEnabled, else isUnconfiguredDefaultInstanceEnabled
- TEXT_GENERATION_FALLBACK_DRIVERS = ["pi","opencode","codex","claudeAgent","cursor","grok","copilot","antigravity"].map ProviderDriverKind.make
- fallbackTextGenerationModelSelection(providerInstances, isEnabled fn, options {includeConfiguredInstances defaultModelSelection policy inferenceServers}) -> ModelSelection|null:
  policy any|local|none ; none => null
  isLocal = isLocalProviderInstance(instance, inferenceServers)
  threadDefault = defaultModelSelection
  selectionsFor(instanceId, driver): config customModels via readCustomModelEntries, check threadDefault custom model exists => [threadDefault, driverDefault] else [driverDefault]
  allCandidates = FALLBACK drivers map defaultInstanceIdForDriver + if includeConfigured !=false then providerInstances entries where driver in FALLBACK
  localCandidates filter isLocal, candidates = policy local? local only else local+non-local
  loops candidates -> selectionsFor -> isEnabled => return selection
- isConcreteLocalModel = !isLegacy && slug != "default"
- localTextGenerationModelSelection(providers, isUsable): filter inference local && usable, models filter concrete, prefer isDefault true else first
- REASONING_OPTION_IDS set
- withLowReasoningOption(selection, provider): find model slug, descriptor where type select and (role reasoning or id in REASONING_OPTION_IDS) and options has low -> return selection with options filtered out descriptor.id + {id, value:"low"}
- sameSelection = id+model equality
- isImplicitTextGenerationSelection: if explicit flag true false; sameSelection vs DEFAULT_SETTINGS.textGen false; chosen list sourceControlWriter, reviewGuide, speechPost, project overrides textGen/sourceWriter/reviewGuide flatMap -> !some sameSelection
- defaultTextGenerationModel(driver): BY_PROVIDER ?? BY_PROVIDER default ?? DEFAULT_TEXT_GEN
- isTextGenerationTargetUsable(settings, providers?, instanceId): if providers undefined or textGenerator exists true; else find provider enabled && isProviderAvailable && isProviderTextGenerationCapable
- resolveSourceControlWriterModelSelection(settings, providers?, projectId): if selection exists && resolveTextGenerationSelectionEnabled(projectId, instanceId) && isUsable => selection else textGen selection
- Only lines 1-300, but file continues merging logic applyServerSettingsPatch etc (other X parts)

## Deps:
- #1942 Array? (but also model.ts already in ortres-provider, contracts types)
- #1952 backgroundActivitySettings for normalize/resolve
- Contracts: DEFAULT_MODEL_BY_PROVIDER etc already in ortres-types?

## Tests: serverSettings.test.ts many cases needed per full file; for this slice need fallback, local selection, low reasoning, implicit check.

## Rust plan rust/crates/ortres-shared/src/server_settings/mod.rs:
- Part1 shared types and mod lines per spec
- Port listed funcs snake_case exact string constants fallback drivers order pi opencode codex claudeAgent cursor grok copilot antigravity
- Need provider types from ortres-types
- Use BTreeMap for deterministic iteration like JS Object.entries? Keep order note: TS object order is insertion, but tests likely don't depend on order except candidates local first
- Implement readCustomModelEntries from model.ts (already ported? check)

## Verify:
cd rust; cargo fmt --check; cargo clippy --workspace -D warnings; cargo test -p ortres-shared

## Blocked reason detailed for comment:
Need #1942 and #1952 merged before port.
