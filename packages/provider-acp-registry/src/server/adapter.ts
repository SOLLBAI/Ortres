import {
  extractClaudeSubagentUpdate,
  extractClaudeSubagentSessionEvent,
  isClaudeProvisionalSubagentTool,
} from "./claudeAcp.ts";
import {
  normalizeDevinSessionUpdate,
  normalizeDevinToolCall,
  extractDevinSubagentUpdate,
  devinAnswerablePermissionOptions,
} from "./devinAcp.ts";
import { extractDroidElicitationForm } from "./droidAcp.ts";
import { makeKimiPromptOutcomeWatch } from "./kimiAcp.ts";
import {
  contextWindowFromError,
  type KiloContextLimits,
  makeKiloContextLimits,
  promptErrorText,
} from "./kiloContextLimits.ts";
import { KILO_COMPACT_COMMAND, makeKiloCompactionNormalizer } from "./kiloCompaction.ts";
import { extractOmpElicitationForm } from "./ompAcp.ts";
import { M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS } from "./m3NativeAcp.ts";
import { extractOpenCodeElicitationForm } from "./opencodeAcp.ts";
import {
  copilotClientCapabilitiesMeta,
  extractCopilotSubagentUpdate,
  isCopilotLostSessionError,
  makeCopilotSubagentRouting,
} from "./copilotAcp.ts";
import { prefersHttpMcpTransport } from "./mcpTransport.ts";
import {
  CLINE_THINKING_LEVELS,
  CLINE_THINKING_OPTION_ID,
  defaultInstanceIdForDriver,
  isClineAcpRegistryAgent,
  ProviderDriverKind,
  type ModelSelection,
} from "@ortres/contracts";
import { readCustomModelEntries } from "@ortres/shared/model";
import { AcpRegistrySettings, isKiloAcpAgent, isLocalAcpSource } from "../settings.ts";
import * as HostProcess from "@ortres/shared/HostProcess";
import { resolveSelfInvocation, type SelfInvocation } from "@ortres/shared/nodeRuntime";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import type * as EffectAcpSchema from "effect-acp/compat";
import * as EffectAcpErrors from "effect-acp/errors";

import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as ProviderContinuationRequests from "@ortres/provider-core/server/ProviderContinuationRequests";
import * as ProviderHost from "@ortres/provider-core/server/ProviderHost";
import {
  normalizeAcpRegistryCommands,
  normalizeAcpRegistryLiveConfiguration,
  normalizeAcpRegistryWebUrl,
} from "./probe.ts";
import * as AcpRegistrySupport from "./AcpRegistrySupport.ts";
import * as AcpRegistryRuntimeCoordinator from "./AcpRegistryRuntimeCoordinator.ts";
import * as AcpRegistrySessionHost from "./AcpRegistrySessionHost.ts";
import * as AcpSessionRuntime from "@ortres/provider-acp/server/AcpSessionRuntime";
import { makeAcpNativeLoggerFactory } from "@ortres/provider-acp/server/nativeLogging";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import { mergeProviderInstanceEnvironment } from "@ortres/provider-core/server/instanceEnvironment";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import { makeProviderFailure } from "@ortres/provider-core/server/failure";
import {
  ProviderAdapterDriverCreateError,
  type ProviderAdapterDriver,
  type ProviderAdapterDriverCreateInput,
} from "@ortres/provider-core/server/adapterDriver";
import {
  AcpProviderCapabilitiesV2,
  makeAcpAdapterV2,
  type AcpAdapterV2ExtensionContext,
  type AcpAdapterV2Flavor,
  type AcpAdapterV2RuntimeInput,
} from "@ortres/provider-acp/server/adapter";

export const ACP_REGISTRY_PROVIDER = ProviderDriverKind.make("acpRegistry");
export const ACP_REGISTRY_DEFAULT_INSTANCE_ID = defaultInstanceIdForDriver(ACP_REGISTRY_PROVIDER);

const DEFAULT_ACP_REGISTRY_SETTINGS = Schema.decodeSync(AcpRegistrySettings)({});
const isAcpRequestError = Schema.is(EffectAcpErrors.AcpRequestError);

export interface AcpRegistryAdapterV2Options {
  readonly instanceId: Parameters<typeof makeAcpAdapterV2>[0]["instanceId"];
  readonly settings: AcpRegistrySettings;
  readonly displayName?: string | undefined;
  readonly environment: NodeJS.ProcessEnv;
  readonly selfInvocation: SelfInvocation;
  readonly nativeLogging?: Parameters<typeof makeAcpAdapterV2>[0]["nativeLogging"];
  readonly makeRuntime?: (
    input: AcpAdapterV2RuntimeInput,
  ) => Effect.Effect<
    AcpSessionRuntime.AcpSessionRuntime["Service"],
    EffectAcpErrors.AcpError,
    ChildProcessSpawner.ChildProcessSpawner | SecureRandom.SecureRandom | Scope.Scope
  >;
  readonly continuationRequests?: Parameters<typeof makeAcpAdapterV2>[0]["continuationRequests"];
  readonly assertComplete?: Effect.Effect<void, EffectAcpErrors.AcpError>;
  /** Where Kilo's learned context windows are kept; without it Kilo gets none from Ortres. */
  readonly contextLimitsCacheDir?: string;
}

// Mistral Vibe's application rate-limit code, outside ACP.
const MISTRAL_VIBE_RATE_LIMITED = -31001;

const MistralVibeSessionRetrying = Schema.Struct({
  sessionId: Schema.String,
  category: Schema.Literals(["rate_limited", "server_error", "timed_out", "connection", "unknown"]),
  detail: Schema.String,
});

/** Mistral Vibe (v2.25.5) reports SDK backoff through this ACP extension. */
export function registerMistralVibeAcpExtensions(context: AcpAdapterV2ExtensionContext) {
  return context.runtime.handleExtNotification(
    "_session/retrying",
    MistralVibeSessionRetrying,
    (notice) =>
      context.reportProviderRetry({
        sessionId: notice.sessionId,
        failure: makeProviderFailure({
          message: notice.detail,
          class:
            notice.category === "rate_limited"
              ? "usage_limit"
              : notice.category === "unknown"
                ? "provider_error"
                : "transport_error",
          retryable: true,
        }),
      }),
  );
}

// Registry agents (Kilo, Cline, …) relay their model API's quota error as a plain
// internal error. An empty balance (402) never resets, so it stays a provider error.
const QUOTA_ERROR_TEXT = /\b429\b|too many requests|rate[ _-]?limit|usage[ _-]?limit|\bquota\b/i;

export function acpRegistryPromptFailure(agentId: string, cause: unknown) {
  return makeProviderFailure({
    cause,
    ...(isAcpRequestError(cause)
      ? {
          message: cause.errorMessage,
          code: String(cause.code),
          class:
            (agentId === "mistral-vibe" && cause.code === MISTRAL_VIBE_RATE_LIMITED) ||
            QUOTA_ERROR_TEXT.test(cause.errorMessage)
              ? ("usage_limit" as const)
              : ("provider_error" as const),
        }
      : { class: "provider_error" as const }),
  });
}

/**
 * The `--thinking` level a runtime launches with, read from the selection of the session that
 * spawns it. Nothing is remembered on the provider instance, so two threads on one instance can
 * run at different levels.
 */
export function clineThinkingForSelection(
  selection: ModelSelection | null,
  defaultThinking: string,
): string {
  const raw = selection?.options?.find((option) => option.id === CLINE_THINKING_OPTION_ID)?.value;
  if (typeof raw !== "string" || raw === "default") return defaultThinking;
  return CLINE_THINKING_LEVELS.includes(raw as (typeof CLINE_THINKING_LEVELS)[number])
    ? raw
    : defaultThinking;
}

function makeAcpRegistryRuntime(
  options: AcpRegistryAdapterV2Options,
  catalog: AcpRegistrySupport.AcpRegistryCatalog["Service"],
  clineThinking?: (selection: ModelSelection) => string,
  kiloLimits?: KiloContextLimits,
) {
  return (
    input: AcpAdapterV2RuntimeInput,
  ): Effect.Effect<
    AcpSessionRuntime.AcpSessionRuntime["Service"],
    EffectAcpErrors.AcpError,
    ChildProcessSpawner.ChildProcessSpawner | SecureRandom.SecureRandom | Scope.Scope
  > =>
    Effect.gen(function* () {
      const { processEnvironment, ...runtimeInput } = input;
      const settings =
        clineThinking === undefined
          ? options.settings
          : { ...options.settings, thinking: clineThinking(input.modelSelection) };
      const resolved = yield* catalog.resolve(settings, input.cwd, options.environment).pipe(
        Effect.mapError(
          (cause) =>
            new EffectAcpErrors.AcpSpawnError({
              command: options.settings.agentId || ACP_REGISTRY_PROVIDER,
              cause,
            }),
        ),
      );
      const baseSpawn =
        processEnvironment === undefined
          ? resolved.spawn
          : {
              ...resolved.spawn,
              env: { ...resolved.spawn.env, ...processEnvironment },
            };
      // Kilo learns the context windows its config leaves out, so it compacts before overflowing.
      const kiloEnvironment =
        kiloLimits === undefined ? {} : yield* kiloLimits.environmentFor(baseSpawn);
      const spawn =
        Object.keys(kiloEnvironment).length === 0
          ? baseSpawn
          : {
              ...baseSpawn,
              env: { ...baseSpawn.env, ...kiloEnvironment },
              // Without an env of its own the child inherits the host's; keep that.
              ...(baseSpawn.env === undefined ? { extendEnv: true } : {}),
            };
      const context = yield* Layer.build(
        AcpSessionRuntime.layer({
          ...runtimeInput,
          spawn,
          ...(options.settings.authMethodId ? { authMethodId: options.settings.authMethodId } : {}),
          customModels: readCustomModelEntries(options.settings.customModels).map(
            (entry) => entry.slug,
          ),
        }),
      );
      return yield* Effect.service(AcpSessionRuntime.AcpSessionRuntime).pipe(
        Effect.provide(context),
      );
    });
}

/**
 * Registry agents verified to run many `session/new` sessions on one connection, so their
 * sessions share processes. Sharing drops traffic for sessions the agent never named; Kilo
 * (matched by `isKilo`) reports only the sessions ACP opened, never its subagents'.
 */
const MULTI_SESSION_ACP_AGENT_IDS: ReadonlySet<string> = new Set();

const isHermes = (
  initializeResult: AcpSessionRuntime.AcpSessionRuntimeStartResult["initializeResult"],
) => initializeResult.agentInfo?.name === "hermes-agent";

export const acpRegistryStartupKey = (
  options: Pick<AcpRegistryAdapterV2Options, "instanceId" | "settings">,
): string =>
  isLocalAcpSource(options.settings.source)
    ? `local:${options.instanceId}`
    : options.settings.agentId;

export const makeAcpRegistryAdapterV2 = Effect.fn("makeAcpRegistryAdapterV2")(function* (
  options: AcpRegistryAdapterV2Options,
) {
  const catalog = yield* AcpRegistrySupport.AcpRegistryCatalog;
  const runtimeCoordinator = Option.getOrUndefined(
    yield* Effect.serviceOption(AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator),
  );
  const registryAgentId = isLocalAcpSource(options.settings.source) ? "" : options.settings.agentId;
  const isCline = isClineAcpRegistryAgent({
    agentId: registryAgentId,
    command: options.settings.commandPath,
    args: options.settings.commandArgs,
    displayName: options.displayName,
  });
  const clineDefaultThinking = options.settings.thinking;
  const readClineThinking = (selection: ModelSelection | null): string =>
    clineThinkingForSelection(selection, clineDefaultThinking);
  const startupKey = acpRegistryStartupKey(options);
  const isDevin = registryAgentId === "devin";
  // Kilo puts each MCP server's `instructions` in its system prompt (`<mcp_instructions>`).
  const isKilo = isKiloAcpAgent(options.settings);
  const isAntigravityCli =
    isLocalAcpSource(options.settings.source) &&
    /^agy(\.exe|\.cmd)?$/i.test(options.settings.commandPath.split(/[\\/]/).pop() ?? "");
  const isOmp =
    isLocalAcpSource(options.settings.source) &&
    /^omp(\.exe|\.cmd)?$/i.test(options.settings.commandPath.split(/[\\/]/).pop() ?? "");
  const isOpenCode =
    registryAgentId === "opencode" ||
    registryAgentId === "opencode-v2" ||
    (isLocalAcpSource(options.settings.source) &&
      /^opencode(?:-v2)?(\.exe|\.cmd)?$/i.test(
        options.settings.commandPath.split(/[\\/]/).pop() ?? "",
      ));
  // Local installs launch the `copilot` binary directly with no registry id.
  const isCopilot =
    registryAgentId === "github-copilot-cli" ||
    (isLocalAcpSource(options.settings.source) &&
      /^copilot(\.exe|\.cmd)?$/i.test(options.settings.commandPath.split(/[\\/]/).pop() ?? ""));
  const isKimi =
    registryAgentId === "kimi-code" ||
    (isLocalAcpSource(options.settings.source) &&
      /^kimi(\.exe|\.cmd)?$/i.test(options.settings.commandPath.split(/[\\/]/).pop() ?? ""));
  const isClaude =
    registryAgentId === "claude-acp" ||
    (isLocalAcpSource(options.settings.source) &&
      /^claude-agent-acp(\.exe|\.cmd)?$/i.test(
        options.settings.commandPath.split(/[\\/]/).pop() ?? "",
      ));
  const isDroid =
    registryAgentId === "factory-droid" ||
    (isLocalAcpSource(options.settings.source) &&
      /^(?:factory-)?droid(\.exe|\.cmd)?$/i.test(
        options.settings.commandPath.split(/[\\/]/).pop() ?? "",
      ));
  const isGlm =
    registryAgentId === "glm-acp-agent" ||
    (isLocalAcpSource(options.settings.source) &&
      /^glm(?:-acp-agent)?(\.exe|\.cmd)?$/i.test(
        options.settings.commandPath.split(/[\\/]/).pop() ?? "",
      ));
  const isVibe =
    registryAgentId === "mistral-vibe" ||
    (isLocalAcpSource(options.settings.source) &&
      /^(?:mistral-)?vibe(?:-acp)?(\.exe|\.cmd)?$/i.test(
        options.settings.commandPath.split(/[\\/]/).pop() ?? "",
      ));
  const kiloLimits =
    isKilo && options.contextLimitsCacheDir !== undefined
      ? yield* makeKiloContextLimits({
          cacheDir: options.contextLimitsCacheDir,
          instanceId: options.instanceId,
        })
      : undefined;
  const runtimeOptions = isClaude
    ? {
        ...options,
        environment: {
          ...options.environment,
          CLAUDE_AGENT_ACP_EXPERIMENTAL_V2:
            options.environment.CLAUDE_AGENT_ACP_EXPERIMENTAL_V2 ?? "1",
        },
      }
    : options;
  const watchKimiPromptOutcome = isKimi
    ? yield* makeKimiPromptOutcomeWatch(options.environment.KIMI_CODE_HOME)
    : undefined;
  const copilotRouting = isCopilot ? makeCopilotSubagentRouting() : undefined;
  // Copilot CLI 1.0.105 rejects stdio MCP servers from the client, and Command Code cannot
  // start the stdio bridge on Windows (it spawns MCP commands through cmd.exe, which splits
  // the unquoted "Ortres (Beta).exe" path). Both take T3's MCP endpoint over ACP HTTP.
  // Kilo takes it too: an HTTP server needs no bridge process per session.
  const useHttpMcpServers =
    copilotRouting !== undefined || isKilo || prefersHttpMcpTransport(options.settings);
  const flavor: AcpAdapterV2Flavor = {
    driver: ACP_REGISTRY_PROVIDER,
    // Cancelling a Copilot prompt also kills the background agents it started.
    capabilities: isCopilot
      ? {
          ...AcpProviderCapabilitiesV2,
          turns: { ...AcpProviderCapabilitiesV2.turns, supportsSteeringByInterruptRestart: false },
        }
      : isKilo
        ? {
            ...AcpProviderCapabilitiesV2,
            tools: { ...AcpProviderCapabilitiesV2.tools, readsMcpServerInstructions: true },
          }
        : AcpProviderCapabilitiesV2,
    customModels: readCustomModelEntries(options.settings.customModels).map((entry) => entry.slug),
    ...(isKilo
      ? { supportsCompaction: true, normalizeSessionUpdate: makeKiloCompactionNormalizer() }
      : { compactViaAdvertisedCommand: true }),
    // Inert until the multi-session ACP runtime reads this capability.
    ...(options.settings.source === "m3-native" && M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS
      ? {
          supportsMultipleSessionsPerProcess: true,
          // The host keeps the cwd and MCP servers per session, so one folder can share a process.
          sharedProcessNeedsDistinctDirectories: false,
        }
      : {}),
    ...(isCline
      ? {
          // Cline titles a task from the start of the first prompt, so its user request
          // must come before the injected instruction block.
          userRequestBeforeInstructions: true,
          // `--thinking` is a launch flag, so picking a level restarts the runtime and the
          // generic ACP option loop must not try to send this synthetic id.
          ownedModelOptionIds: [CLINE_THINKING_OPTION_ID],
          selectionRequiresRuntimeRestart: (previous: ModelSelection, next: ModelSelection) =>
            readClineThinking(previous) !== readClineThinking(next),
        }
      : {}),
    ...(isAntigravityCli ? { wakeOnDetachedRequest: true, replyEndsWithUsageUpdate: true } : {}),
    promptFailure: (cause) =>
      acpRegistryPromptFailure(isVibe ? "mistral-vibe" : registryAgentId, cause),
    ...(isDroid
      ? { extractElicitationForm: extractDroidElicitationForm }
      : isOmp
        ? { extractElicitationForm: extractOmpElicitationForm }
        : isOpenCode
          ? { extractElicitationForm: extractOpenCodeElicitationForm }
          : {}),
    // glm-acp-agent is the one agent whose per-turn usage a live probe has verified.
    ...(isGlm ? { reportsPerTurnPromptUsage: true } : {}),
    ...(watchKimiPromptOutcome === undefined
      ? {}
      : {
          watchPromptOutcome: (sessionId: string) =>
            Effect.map(
              watchKimiPromptOutcome(sessionId),
              (check) => (result: EffectAcpSchema.PromptResponse) =>
                Effect.map(check(result), (failure) =>
                  failure === undefined
                    ? undefined
                    : { failure, threadDisposition: "reusable" as const },
                ),
            ),
        }),
    ...(isVibe ? { registerExtensions: registerMistralVibeAcpExtensions } : {}),
    ...(isClaude
      ? {
          followAgentWorkState: true,
          extractSubagentUpdate: extractClaudeSubagentUpdate,
          isProvisionalSubagentTool: isClaudeProvisionalSubagentTool,
          extractSubagentSessionEvent: extractClaudeSubagentSessionEvent,
        }
      : {}),
    // Hermes replies on the root session when a background process it started exits; no
    // prompt response follows, so the continuation ends on the deferred-finalize debounce.
    // Hermes is not in the public registry and may run through a wrapper, so only its
    // initialize reply identifies it. agy does the same and is known by its command.
    enablePostSettleContinuation: (initializeResult) =>
      isAntigravityCli || isHermes(initializeResult),
    deferFinalizeForBackgroundWork: (initializeResult) =>
      isAntigravityCli || isHermes(initializeResult),
    ...(isDevin
      ? {
          clientCapabilitiesMeta: {
            "cognition.ai/subagentSupport": true,
            "cognition.ai/messageGrouping": true,
          },
          normalizeSessionUpdate: normalizeDevinSessionUpdate,
          normalizeToolCall: normalizeDevinToolCall,
          extractSubagentUpdate: extractDevinSubagentUpdate,
          answerablePermissionOptions: devinAnswerablePermissionOptions,
        }
      : {}),
    ...(copilotRouting === undefined
      ? {}
      : {
          clientCapabilitiesMeta: copilotClientCapabilitiesMeta,
          deferMcpTools: true,
          registerExtensions: copilotRouting.registerExtensions,
          normalizeSessionUpdate: copilotRouting.normalizeSessionUpdate,
          extractSubagentUpdate: extractCopilotSubagentUpdate,
          restartRuntimeAfterPromptError: isCopilotLostSessionError,
          // A finished background agent wakes the root after assistant.idle settled the run.
          enablePostSettleContinuation: true,
          // session/new reports a built-in default, not the model Copilot runs (github/copilot-cli#5363).
          alwaysSetModel: true,
        }),
    mcpOverHttp: useHttpMcpServers,
    ...(MULTI_SESSION_ACP_AGENT_IDS.has(registryAgentId) || isKilo
      ? { supportsMultipleSessionsPerProcess: true }
      : {}),
    makeRuntime:
      options.makeRuntime ??
      makeAcpRegistryRuntime(
        runtimeOptions,
        catalog,
        isCline ? readClineThinking : undefined,
        kiloLimits,
      ),
    ...(kiloLimits === undefined
      ? {}
      : {
          // A refusal naming the model's real window is kept for the next Kilo process.
          observePromptError: (error: unknown, selection: ModelSelection | null) => {
            const context = contextWindowFromError(promptErrorText(error));
            if (context !== undefined && selection !== null)
              kiloLimits.learn(selection.model, context);
          },
        }),
    ...(runtimeCoordinator === undefined
      ? {}
      : {
          onAvailableCommandsUpdate: (commands) =>
            runtimeCoordinator.publishAvailableCommands(
              options.instanceId,
              normalizeAcpRegistryCommands(isKilo ? [...commands, KILO_COMPACT_COMMAND] : commands),
            ),
          // A new Copilot session starts at its own effort, not the one the composer shows.
          ...(isCopilot
            ? {
                unsetOptionDefaults: runtimeCoordinator
                  .getLiveConfiguration(options.instanceId)
                  .pipe(
                    Effect.map(
                      Option.match({
                        onNone: () => [],
                        onSome: ({ configOptions }) =>
                          configOptions.flatMap((descriptor) =>
                            descriptor.type === "select" &&
                            descriptor.role === "reasoning" &&
                            descriptor.currentValue !== undefined
                              ? [{ id: descriptor.id, value: descriptor.currentValue }]
                              : [],
                          ),
                      }),
                    ),
                  ),
              }
            : {}),
          onSessionConfigurationUpdate: (configOptions, modeState, modelState) =>
            runtimeCoordinator.publishLiveConfiguration(
              options.instanceId,
              normalizeAcpRegistryLiveConfiguration(configOptions, modeState, modelState),
            ),
          onUrlElicitation: ({ elicitationId, url, message }) => {
            const normalizedUrl = normalizeAcpRegistryWebUrl(url);
            if (normalizedUrl === undefined || elicitationId.trim().length === 0) {
              return Effect.succeed(false);
            }
            return runtimeCoordinator.requestUrlAuthentication(options.instanceId, {
              elicitationId: elicitationId.trim().slice(0, 256),
              url: normalizedUrl,
              message: message.trim().slice(0, 1_024),
            });
          },
          withRuntimeStartup: <A, E, R>(effect: Effect.Effect<A, E, R>) =>
            runtimeCoordinator.withForegroundStartup(startupKey, effect),
        }),
    ...(options.assertComplete === undefined ? {} : { assertComplete: options.assertComplete }),
  };
  return yield* makeAcpAdapterV2({
    instanceId: options.instanceId,
    flavor,
    selfInvocation: options.selfInvocation,
    ...(options.continuationRequests === undefined
      ? {}
      : { continuationRequests: options.continuationRequests }),
    // Devin runs commands through client terminals and has no ask mode over ACP to fall back on.
    ...(isDevin
      ? {
          clientTerminals: {
            environment: options.environment,
            shellCommands: true,
          },
        }
      : {}),
    ...(options.nativeLogging === undefined ? {} : { nativeLogging: options.nativeLogging }),
  });
});

export type AcpRegistryAdapterV2DriverEnv =
  | ChildProcessSpawner.ChildProcessSpawner
  | SecureRandom.SecureRandom
  | FileSystem.FileSystem
  | AcpRegistrySupport.AcpRegistryCatalog
  | IdAllocator.IdAllocatorV2
  | Path.Path
  | McpProviderSessions.McpProviderSessions
  | ProviderEventLoggers.ProviderEventLoggers
  | ProviderHost.ProviderHost;

export const AcpRegistryAdapterV2Driver: ProviderAdapterDriver<
  AcpRegistrySettings,
  AcpRegistryAdapterV2DriverEnv
> = {
  driverKind: ACP_REGISTRY_PROVIDER,
  configSchema: AcpRegistrySettings,
  defaultConfig: (): AcpRegistrySettings => DEFAULT_ACP_REGISTRY_SETTINGS,
  create: Effect.fn("AcpRegistryAdapterV2Driver.create")(
    function* (input: ProviderAdapterDriverCreateInput<AcpRegistrySettings>) {
      const hostEnvironment = yield* HostProcess.Environment;
      const selfInvocation = yield* resolveSelfInvocation();
      const providerEventLoggers = yield* ProviderEventLoggers.ProviderEventLoggers;
      const makeNativeLogger = yield* makeAcpNativeLoggerFactory();
      const settings = { ...input.config, enabled: input.enabled };
      const adapter = yield* makeAcpRegistryAdapterV2({
        instanceId: input.instanceId,
        settings,
        displayName: input.displayName,
        environment: yield* mergeProviderInstanceEnvironment(input.environment, hostEnvironment),
        contextLimitsCacheDir: (yield* ProviderHost.ProviderHost).paths.providerStatusCacheDir,
        selfInvocation,
        continuationRequests: yield* ProviderContinuationRequests.ProviderContinuationRequests,
        nativeLogging: (threadId) =>
          makeNativeLogger({
            nativeEventLogger: providerEventLoggers.native,
            provider: ACP_REGISTRY_PROVIDER,
            threadId,
          }),
      });
      const sessionHost = yield* Effect.serviceOption(
        AcpRegistrySessionHost.AcpRegistrySessionHost,
      );
      if (Option.isNone(sessionHost)) return adapter;
      return yield* sessionHost.value.host({
        adapter,
        instance: input,
        hostEnvironment,
        selfInvocation,
        startupKey: acpRegistryStartupKey({ instanceId: input.instanceId, settings }),
      });
    },
    (effect, input) =>
      effect.pipe(
        Effect.mapError(
          (cause) =>
            new ProviderAdapterDriverCreateError({
              driver: ACP_REGISTRY_PROVIDER,
              instanceId: input.instanceId,
              detail: "Failed to create ACP Registry adapter.",
              cause,
            }),
        ),
      ),
  ),
};
