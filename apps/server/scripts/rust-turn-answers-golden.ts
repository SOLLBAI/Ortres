// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what this server makes of made-up model servers, for ortresd without Node.
import "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import {
  type InferenceApiProtocol,
  InferenceServerId,
  type InferenceServerSnapshot,
  ProviderDriverKind,
  ProviderInstanceId,
} from "@ortres/contracts";
import * as InferenceGateway from "@ortres/provider-core/server/inferenceGateway";
import { collectLocalUsageModels } from "@ortres/shared/usageMerge";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as InferenceGatewayAccess from "../src/inference/InferenceGatewayAccess.ts";
import * as InferenceServerRegistry from "../src/inference/InferenceServerRegistry.ts";
import * as McpSessionRegistry from "../src/mcp/McpSessionRegistry.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-turn-answers-golden.ts <output.json>");
const output = NodePath.resolve(target);

const rtx = InferenceServerId.make("rtx");
const linked = ProviderInstanceId.make("pi_local");
const unlinked = ProviderInstanceId.make("pi");
const pi = ProviderDriverKind.make("pi");

const ready: InferenceServerSnapshot = {
  id: rtx,
  displayName: "The RTX",
  baseUrl: "http://localhost:8888/v1",
  enabled: true,
  status: "ready",
  checkedAt: null,
  models: [
    { id: "plain" },
    {
      id: "Lab/GLM-5.3-Flash",
      servedContextWindow: 813_056,
      trainedContextWindow: 1_000_000,
      maxOutputTokens: 4096,
      reasoningEfforts: ["high", "low"],
      capabilities: {
        image: { supported: false, source: "checked", checkedAt: "2026-11-07T00:00:00Z" },
      },
    },
  ],
  apiProtocols: ["chat-completions", "messages"],
};
const { apiProtocols: _, ...unconfirmed } = ready;

interface GatewayCase {
  readonly instanceId?: ProviderInstanceId;
  readonly protocol?: InferenceApiProtocol;
  readonly snapshots?: ReadonlyArray<InferenceServerSnapshot>;
  /** Null for a server that is not registered any more. */
  readonly enabled?: boolean | null;
}

const gateways: ReadonlyArray<GatewayCase> = [
  {},
  { instanceId: unlinked },
  { instanceId: ProviderInstanceId.make("gone") },
  { protocol: "messages" },
  { protocol: "completions" },
  { protocol: "responses" },
  { enabled: false },
  { enabled: null },
  { enabled: null, snapshots: [] },
  { snapshots: [] },
  { snapshots: [{ ...ready, status: "unreachable" }] },
  { snapshots: [unconfirmed] },
  { snapshots: [{ ...ready, models: [] }] },
];

const resolve = Effect.fn("resolve")(function* (entry: GatewayCase) {
  const { instanceId = linked, protocol = "chat-completions", snapshots = [ready] } = entry;
  const enabled = entry.enabled === undefined ? true : entry.enabled;
  const settings = {
    inferenceServers:
      enabled === null
        ? {}
        : { [rtx]: { baseUrl: "http://localhost:8888/v1", apiKey: "", enabled } },
    providerInstances: {
      [linked]: { driver: pi, inferenceServerId: rtx },
      [unlinked]: { driver: pi },
    },
  };
  const layer = InferenceGatewayAccess.layer.pipe(
    Layer.provide([
      ServerSettings.layerTest(settings),
      Layer.mock(InferenceServerRegistry.InferenceServerRegistry)({
        current: Effect.succeed(snapshots),
      }),
      Layer.mock(McpSessionRegistry.McpSessionRegistry)({}),
    ]),
  );
  const resolution = yield* InferenceGateway.InferenceGatewayAccess.pipe(
    Effect.flatMap((access) => access.resolve(instanceId, protocol)),
    Effect.provide(layer),
  );
  return { instanceId, protocol, snapshots, settings, resolution: resolution ?? null };
});

const model = (slug: string) => ({ slug, name: slug, isCustom: false, capabilities: null });
const usageProviders = [
  { inference: "local" as const, models: [model(" Mine/Big "), model("ｚ"), model("😀")] },
  { inferenceServerId: rtx, models: [model("Linked")] },
  { inference: "local" as const, inferenceServerId: rtx, models: [model("both")] },
  { inferenceServerId: InferenceServerId.make("gone"), models: [model("gone")] },
  { models: [model("cloud")] },
];
const usages = [
  { providers: usageProviders, servers: [ready] },
  { providers: usageProviders, servers: [{ ...ready, enabled: false }] },
  { providers: [], servers: [] },
].map((entry) => ({
  ...entry,
  localModels: [...collectLocalUsageModels(entry.providers, entry.servers)].sort(),
}));

const golden = { gateways: await Effect.runPromise(Effect.forEach(gateways, resolve)), usages };
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(`Recorded ${golden.gateways.length} resolutions and ${usages.length} usage plans.`);
