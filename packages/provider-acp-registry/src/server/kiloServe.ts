import { ProviderDriverKind } from "@ortres/contracts";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import type { ProviderDriverCreateInput } from "@ortres/provider-core/server/driver";
import * as ProviderHost from "@ortres/provider-core/server/ProviderHost";
import { makeOpenCodeDriver, type OpenCodeFlavor } from "@ortres/provider-opencode/server";
import {
  openCodeRequestHeaders,
  OpenCodeRuntimeError,
} from "@ortres/provider-opencode/server/OpenCodeRuntime";
import { OpenCodeSettings } from "@ortres/provider-opencode/settings";
import * as HostProcess from "@ortres/shared/HostProcess";
import { resolveSelfInvocation } from "@ortres/shared/nodeRuntime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientRequest from "effect/http/HttpClientRequest";
import * as HttpClientResponse from "effect/http/HttpClientResponse";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";

import { isLocalAcpSource, type AcpRegistrySettings } from "../settings.ts";
import { AcpRegistrySessionHost } from "./AcpRegistrySessionHost.ts";
import { acpRegistryStartupKey } from "./adapter.ts";
import {
  contextWindowFromError,
  KILO_CONFIG_CONTENT_ENV,
  makeKiloContextLimits,
} from "./kiloContextLimits.ts";

/** Set on a Kilo instance to keep one `kilo acp` process per folder instead of a shared server. */
export const KILO_ACP_ENV = "ORTRES_KILO_ACP";

const NAME = "Kilo Code";
const decodeOpenCodeSettings = Schema.decodeSync(OpenCodeSettings);
const KiloConfig = Schema.fromJsonString(Schema.Record(Schema.String, Schema.Unknown));
const decodeConfig = Schema.decodeUnknownOption(KiloConfig);
const encodeConfig = Schema.encodeSync(KiloConfig);

/**
 * Whether a saved `kilo acp` instance runs on `kilo serve`. Each `kilo acp` holds about 850 MB and
 * keeps MCP servers per folder, so agents sharing a folder each needed their own. One server takes
 * them all. A command with other arguments is the user's own and stays on ACP.
 */
export function runsKiloServe(
  input: Pick<ProviderDriverCreateInput<AcpRegistrySettings>, "config" | "environment">,
): boolean {
  const { config } = input;
  return (
    isLocalAcpSource(config.source) &&
    /^kilo(?:code)?(\.exe|\.cmd)?$/i.test(config.commandPath.trim().split(/[\\/]/).pop() ?? "") &&
    config.commandArgs.length === 1 &&
    config.commandArgs[0] === "acp" &&
    !(input.environment ?? []).some(({ name, value }) => name === KILO_ACP_ENV && value === "1")
  );
}

/**
 * Kilo copies the project into a Git repository of its own before each step, and over `serve` asks
 * the user when a large project makes that slow, which would hold an unattended agent. Ortres
 * keeps its own checkpoints and never reads Kilo's, so they are off unless the user's value of the
 * variable names the setting.
 */
export function withoutKiloSnapshots(environment: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  const overlay = decodeConfig(environment[KILO_CONFIG_CONTENT_ENV] ?? "{}");
  return Option.isNone(overlay)
    ? environment
    : {
        ...environment,
        [KILO_CONFIG_CONTENT_ENV]: encodeConfig({ snapshot: false, ...overlay.value }),
      };
}

/**
 * Kilo behind its ACP instance: `serve` reads the same session store under the same ids, so with
 * the driver kind and option ids kept, threads started over ACP resume and saved choices apply.
 */
export const createKiloServeInstance = Effect.fn("createKiloServeInstance")(function* (
  input: ProviderDriverCreateInput<AcpRegistrySettings>,
) {
  const host = yield* ProviderHost.ProviderHost;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const httpClient = yield* HttpClient.HttpClient;
  const limits = yield* makeKiloContextLimits({
    cacheDir: host.paths.providerStatusCacheDir,
    instanceId: input.instanceId,
  });
  const flavor: OpenCodeFlavor = {
    driver: ProviderDriverKind.make("acpRegistry"),
    name: NAME,
    optionIds: { variant: "effort", agent: "mode" },
    moveSession: ({ url, serverPassword, sessionID, directory }) =>
      HttpClientRequest.post(`${url}/experimental/control-plane/move-session`, {
        headers: openCodeRequestHeaders({
          directory,
          ...(serverPassword === undefined ? {} : { serverPassword }),
        }),
      }).pipe(
        HttpClientRequest.bodyJson({ sessionID, destination: { directory } }),
        Effect.flatMap(httpClient.execute),
        Effect.flatMap(HttpClientResponse.filterStatusOk),
        Effect.asVoid,
        Effect.mapError(
          (cause) =>
            new OpenCodeRuntimeError({
              operation: "session.move",
              detail: `Kilo Code could not move this conversation to ${directory}.`,
              cause,
            }),
        ),
      ),
    prepareEnvironment: (env) =>
      limits.environmentFor({ command: input.config.commandPath, args: ["acp"], env }).pipe(
        Effect.map((extra) => withoutKiloSnapshots({ ...env, ...extra })),
        Effect.provideService(ChildProcessSpawner.ChildProcessSpawner, spawner),
      ),
    environmentKey: limits.key,
    // A refusal naming the model's real window is kept for the next server process.
    onSessionError: ({ message, model }) => {
      const context = contextWindowFromError(message);
      if (context !== undefined) limits.learn(model, context);
    },
    present: (provider) => ({
      ...provider,
      displayName: input.displayName ?? NAME,
      auth: { status: provider.auth.status, canLogout: false },
      ...(provider.message === undefined
        ? {}
        : { message: provider.message.replaceAll("OpenCode", NAME) }),
      setup: { canInstall: false, canAuthenticate: provider.installed },
      // Listing and importing sessions still goes through `kilo acp`, only while Settings asks.
      ...(provider.installed && provider.status === "ready"
        ? {
            nativeSessions: { canList: true, canLoad: true, canResume: true, canDelete: false },
            configurableProviders: false,
          }
        : {}),
    }),
  };
  const instance = yield* makeOpenCodeDriver(flavor).create({
    ...input,
    config: decodeOpenCodeSettings({
      enabled: input.enabled,
      binaryPath: input.config.commandPath,
      customModels: input.config.customModels,
    }),
  });
  const sessionHost = yield* Effect.serviceOption(AcpRegistrySessionHost);
  if (Option.isNone(sessionHost)) return instance;
  if (input.inferenceServerId !== undefined) {
    yield* Effect.logWarning(
      "ortresd cannot reach this instance's inference server, so this server runs its agents",
      { instanceId: input.instanceId },
    );
    return instance;
  }
  // `runsKiloServe` reads only the instance's variables, and a host must choose as it did here.
  const { [KILO_ACP_ENV]: _, ...hostEnvironment } = yield* HostProcess.Environment;
  const hosted = yield* sessionHost.value.host({
    adapter: instance.orchestrationAdapter,
    instance: input,
    hostEnvironment,
    selfInvocation: yield* resolveSelfInvocation(),
    startupKey: acpRegistryStartupKey({
      instanceId: input.instanceId,
      settings: { ...input.config, enabled: input.enabled },
    }),
  });
  return {
    ...instance,
    orchestrationAdapter: {
      ...hosted,
      openSession: (session: ProviderAdapter.ProviderAdapterV2OpenSessionInput) =>
        hosted.openSession(session).pipe(Effect.map(withOpenCodeSessionMembers)),
    },
  };
});

/** What the OpenCode adapter answers from its own memory, for a session run elsewhere. */
function withOpenCodeSessionMembers(
  session: ProviderAdapter.ProviderAdapterV2SessionRuntime,
): ProviderAdapter.ProviderAdapterV2SessionRuntime {
  if (session.resumeTurn !== undefined) return session;
  // Defined on the session itself: a copy would freeze what its getters read.
  return Object.defineProperties(session, {
    resumeTurn: {
      enumerable: true,
      value: (turn: ProviderAdapter.ProviderAdapterV2ResumeTurnInput) =>
        session.startTurn(ProviderAdapter.resumeTurnInput(turn)),
    },
    // The pooled server takes a session of any folder.
    willShareProcessWith: {
      enumerable: true,
      value: () => session.sharedProcessKey !== undefined,
    },
  });
}
