// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what this server's catalog makes of made-up ACP agents, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as EffectNodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  DEFAULT_SERVER_SETTINGS,
  ProviderDriverKind,
  type ServerSettings,
} from "@ortres/contracts";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import type { ProviderInstance } from "@ortres/provider-core/server/driver";
import * as ProviderHost from "@ortres/provider-core/server/ProviderHost";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientResponse from "effect/http/HttpClientResponse";

import * as ProviderSessionManager from "../src/orchestration-v2/ProviderSessionManager.ts";
import * as OrtresdAcpManagement from "../src/ortresd/OrtresdAcpManagement.ts";
import * as ProviderInstanceRegistry from "../src/provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../src/provider/ProviderRegistry.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-acp-without-node-golden.ts <output.json>");
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
/** In the order they run: each finds the folders and the index that those before it left. */
type Step =
  /** What the registry serves from now on, and nothing for a registry that is down. */
  | { readonly serve: string | null }
  | {
      readonly step: string;
      readonly op: "inspect" | "resolve";
      readonly settings: Json;
      readonly answer?: unknown;
    }
  | {
      readonly step: string;
      readonly op: "uninstallable";
      readonly agentId: string;
      readonly providerInstances: Json;
      readonly answer?: unknown;
    };

const home = requireGoldenPath(NodePath.join(goldenHome, "acp"));
const bin = NodePath.join(home, "bin");
const registryUrl = "https://registry.test/registry.json";
const environment = { PATH: bin, MADE_UP: "given" };
const archive = "a made-up agent";
const digest = NodeCrypto.createHash("sha256").update(archive).digest("hex");

NodeFS.mkdirSync(bin, { recursive: true });
// Each platform finds one of the two under the name without an ending. None is ever started.
for (const name of ["npm", "npm.exe", "tool.exe"]) {
  NodeFS.writeFileSync(NodePath.join(bin, name), "", { mode: 0o755 });
}

const targets = ["darwin", "linux", "windows"].flatMap((os) => [`${os}-aarch64`, `${os}-x86_64`]);
const binary = (file: string, more: Json = {}): Json => ({
  binary: Object.fromEntries(
    targets.map((name) => [
      name,
      { archive: `https://registry.test/${file}`, cmd: "./bin/agent.exe", ...more },
    ]),
  ),
});
const agent = (id: string, distribution: Json, more: Json = {}): Json => ({
  id,
  name: id,
  version: "1.0.0",
  description: "A made-up agent",
  distribution,
  ...more,
});
const index = (agents: ReadonlyArray<Json>) => JSON.stringify({ version: "1.0.0", agents });
const others = [
  agent(
    "alpha",
    binary("agent.bin", { args: ["acp"], env: { FROM: "registry" }, sha256: digest }),
    {
      website: "https://alpha.test/",
      repository: "https://code.test/alpha",
    },
  ),
  agent("cline", binary("agent.bin", { args: ["--acp"] })),
  agent("forged", binary("agent.bin", { sha256: "0".repeat(64) })),
  agent("package", { npx: { package: "@made/up@1.0.0", args: ["--stdio"] } }),
  agent("python", { uvx: { package: "made-up@1.0.0" } }),
  agent("antigravity-acp", binary("agent.bin")),
  agent("unsafe", binary("agent.bin", { cmd: "../agent.exe" })),
  agent("lost", binary("missing.bin")),
];
const first = index([...others, agent("moved", binary("missing.bin"))]);
const second = index([...others, agent("moved", binary("agent.bin"), { version: "2.0.0" })]);

const inspect = (step: string, settings: Json): Step => ({ step, op: "inspect", settings });
const resolve = (step: string, settings: Json): Step => ({ step, op: "resolve", settings });
const uninstallable = (step: string, agentId: string, providerInstances: Json): Step => ({
  step,
  op: "uninstallable",
  agentId,
  providerInstances,
});
const instance = (config: unknown, driver = "acpRegistry"): Json => ({
  lab: { driver, enabled: true, config },
});

const steps: ReadonlyArray<Step> = [
  { serve: null },
  inspect("no agent", {}),
  resolve("no agent", {}),
  inspect("no registry", { agentId: "alpha" }),
  { serve: "{" },
  inspect("a registry without JSON", { agentId: "alpha" }),
  { serve: '{"agents":1}' },
  resolve("a registry without agents", { agentId: "alpha" }),
  { serve: first },
  inspect("a binary that is not there", { agentId: "alpha" }),
  // From here on the index comes from memory.
  { serve: null },
  inspect("an unknown agent", { agentId: "nobody" }),
  resolve("an unknown agent", { agentId: "nobody" }),
  inspect("a distribution the agent lacks", { agentId: "alpha", distribution: "uvx" }),
  resolve("a distribution the agent lacks", { agentId: "alpha", distribution: "uvx" }),
  inspect("a command that leaves its folder", { agentId: "unsafe" }),
  resolve("a command that leaves its folder", { agentId: "unsafe" }),
  resolve("a binary", { agentId: " alpha " }),
  inspect("a binary that is there", { agentId: "alpha" }),
  resolve("a binary that is there", { agentId: "alpha" }),
  resolve("a binary that thinks", { agentId: "cline", thinking: "High" }),
  resolve("a binary with another digest", { agentId: "forged" }),
  inspect("a binary with another digest", { agentId: "forged" }),
  resolve("a binary that unpacks itself", { agentId: "antigravity-acp" }),
  inspect("a package", { agentId: "package" }),
  inspect("a package without its manager", { agentId: "python" }),
  resolve("a package without its manager", { agentId: "python" }),
  inspect("a command of the user", { agentId: "python", commandPath: "tool.exe" }),
  inspect("a missing command of the user", { agentId: "python", commandPath: "gone" }),
  resolve("a missing command of the user", { agentId: "python", commandPath: "gone" }),
  resolve("a command of the user", { agentId: "package", commandPath: "tool.exe" }),
  resolve("an archive that is gone, and no newer index", { agentId: "moved" }),
  { serve: second },
  resolve("an archive that is gone from the newer index too", { agentId: "lost" }),
  { serve: first },
  resolve("a downgraded index", { agentId: "lost" }),
  { serve: second },
  resolve("an archive that a newer index has", { agentId: "moved" }),
  inspect("a local agent without a command", { source: "local" }),
  resolve("a local agent without a command", { source: "local" }),
  inspect("a local agent", { source: "local", commandPath: "tool.exe" }),
  resolve("a local agent", {
    source: "local",
    commandPath: "tool.exe",
    commandArgs: ["--acp", "", " spaced "],
  }),
  resolve("a local agent that thinks", {
    source: "local",
    agentId: "cline",
    commandPath: "tool.exe",
    thinking: "low",
  }),
  inspect("a missing local agent", { source: "local", commandPath: "gone" }),
  resolve("a missing local agent", { source: "local", commandPath: "gone" }),
  uninstallable("an agent nobody uses", "alpha", {}),
  uninstallable("an agent in use", "alpha", instance({ agentId: " alpha " })),
  uninstallable("an agent of the same name elsewhere", "alpha", {
    local: { driver: "acpRegistry", enabled: true, config: { source: "local", agentId: "alpha" } },
    other: { driver: "codex", enabled: true, config: { agentId: "alpha" } },
    odd: { driver: "acpRegistry", enabled: true, config: { agentId: 1 } },
    none: { driver: "acpRegistry", enabled: true, config: null },
  }),
];

let served: string | null = null;
let providerInstances: Json = {};
const http = HttpClient.make((request) =>
  Effect.sync(() => {
    const body =
      request.url === registryUrl ? served : request.url.endsWith("/agent.bin") && archive;
    const response = body ? new Response(body) : new Response(null, { status: 404 });
    return HttpClientResponse.fromWeb(request, response);
  }),
);
const layerHost = Layer.mergeAll(
  NodeServices.layer,
  EffectNodeCrypto.layer,
  Layer.succeed(HttpClient.HttpClient, http),
  Layer.succeed(HostProcess.Environment, environment),
  Layer.mock(ProviderHost.ProviderHost)({
    paths: {
      cwd: home,
      baseDir: home,
      stateDir: NodePath.join(home, "userdata"),
      providerStatusCacheDir: NodePath.join(home, "caches"),
      attachmentsDir: NodePath.join(home, "userdata", "attachments"),
    },
    resolveAttachmentPath: () => null,
    settings: {
      get: Effect.succeed(DEFAULT_SERVER_SETTINGS),
      withSnapshot: (use) =>
        use({ ...DEFAULT_SERVER_SETTINGS, providerInstances } as unknown as ServerSettings),
      changes: Stream.empty,
      subscribe: Effect.succeed(Stream.empty),
    },
  }),
);

const [platform, architecture] = await Effect.runPromise(
  Effect.all([HostProcess.Platform, HostProcess.Architecture]),
);
const decodeSettings = Schema.decodeUnknownSync(AcpRegistrySettings);
const tempFolders = ["TEMP", "TMP", "TMPDIR"];

/** The same on every platform: names the folders, and what only this platform calls so. */
const neutral = (value: unknown): unknown => {
  if (typeof value === "string") {
    const slashes = value.includes(home) ? value.replaceAll("\\", "/") : value;
    return slashes
      .replaceAll(home.replaceAll("\\", "/"), "{{home}}")
      .replaceAll(`${platform}-${architecture}`, "{{platform}}")
      .replaceAll(registryUrl, "{{registry}}")
      .replace(/(\/tools\/[^/]+\/[^/]+\/)(?:darwin|linux|windows)-\w+/u, "$1{{target}}")
      .replace(/\/run-[^/]+$/u, "/{{run}}");
  }
  if (Array.isArray(value)) return value.map(neutral);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [
      tempFolders.includes(key) ? "{{temp}}" : key,
      neutral(item),
    ]),
  );
};

const wire = (result: Result.Result<unknown, AcpRegistrySupport.AcpRegistryError>): unknown =>
  Result.match(result, {
    onSuccess: neutral,
    onFailure: ({ reason, detail }) => ({ error: { reason, detail: neutral(detail) } }),
  });

const answers = Effect.gen(function* () {
  const catalog = yield* AcpRegistrySupport.makeAcpRegistryCatalog({
    cacheDir: NodePath.join(home, "caches"),
    toolsDir: NodePath.join(home, "tools"),
    runtimeTempDir: NodePath.join(home, "userdata", "antigravity-tmp", "acp-registry"),
    registryUrl,
  });
  return yield* Effect.forEach(steps, (step) =>
    Effect.gen(function* () {
      if ("serve" in step) {
        served = step.serve;
        return step;
      }
      if (step.op === "uninstallable") {
        providerInstances = step.providerInstances;
        const asked = yield* catalog.whileUninstallable(step.agentId, () => Effect.void);
        return { ...step, answer: Option.isSome(asked) };
      }
      const settings = decodeSettings(step.settings);
      const asked: Effect.Effect<unknown, AcpRegistrySupport.AcpRegistryError> =
        step.op === "inspect"
          ? catalog.inspect(settings, environment)
          : catalog.resolve(settings, "/work", environment).pipe(
              // The entry of the registry is in the index already.
              Effect.map(({ distribution, spawn }) => ({ distribution, spawn })),
              Effect.scoped,
            );
      return { ...step, answer: wire(yield* Effect.result(asked)) };
    }),
  );
}).pipe(Effect.scoped, Effect.provide(layerHost));

const refusing = {
  driverKind: ProviderDriverKind.make("acpRegistry"),
  snapshot: {
    getSnapshot: Effect.succeed({
      nativeSessions: { canList: true, canDelete: false },
      auth: { canLogout: true },
    }),
  },
  acpSessionManagement: {
    agent: () =>
      Effect.fail(
        AcpRegistrySupport.toAcpRegistryOperationError(
          new AcpRegistrySupport.AcpRegistryError({
            reason: "runner_unavailable",
            detail: "Local ACP executable is not available on this environment's PATH.",
          }),
        ),
      ),
  },
} as unknown as ProviderInstance;
const instances = new Map([
  ["refusing", refusing],
  ["plain", { ...refusing, acpSessionManagement: undefined } as unknown as ProviderInstance],
]);

const management = Effect.gen(function* () {
  const handlers = yield* OrtresdAcpManagement.makeHandlers;
  const open = (instanceId: string) => ({ operationId: instanceId, instanceId, cwd: "/work" });
  return {
    instance: yield* handlers.acpManagementInstance({ instanceId: "refusing" }),
    unknown: yield* handlers.acpManagementInstance({ instanceId: "nobody" }),
    plain: yield* handlers.acpManagementInstance({ instanceId: "plain" }),
    openUnknown: yield* handlers.acpManagementOpen(open("nobody")),
    openRefused: yield* handlers.acpManagementOpen(open("refusing")),
    closeUnknown: yield* handlers.acpManagementClose({ operationId: "nobody" }),
    urlAuthUnknown: yield* handlers.acpManagementUrlAuth({
      operationId: "closed",
      instanceId: "refusing",
      action: { elicitationId: "a", url: "https://sign-in.test/", message: "Sign in" },
    }),
  };
}).pipe(
  Effect.scoped,
  Effect.provide(
    OrtresdAcpManagement.layerRegister.pipe(
      Layer.provideMerge(OrtresdAcpManagement.layer),
      Layer.provideMerge(AcpRegistryRuntimeCoordinator.layer),
      Layer.provide(
        Layer.mergeAll(
          Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
            getInstance: (id) => Effect.succeed(instances.get(id)),
          }),
          Layer.mock(ProviderSessionManager.ProviderSessionManagerV2)({}),
          Layer.mock(ProviderRegistry.ProviderRegistry)({}),
        ),
      ),
    ),
  ),
);

const golden = await Effect.runPromise(
  Effect.gen(function* () {
    return { archive, steps: yield* answers, management: yield* management };
  }),
);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(`Recorded ${golden.steps.length} steps.`);
