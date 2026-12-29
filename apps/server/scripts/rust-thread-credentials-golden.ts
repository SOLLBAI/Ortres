// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what this server answers about the credentials of its agents, for ortresd without Node.
import "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  EnvironmentId,
  InferenceServerId,
  type ServerSettingsPatch,
  ThreadId,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import { HttpServer } from "effect/http";
import * as HttpRouter from "effect/http/HttpRouter";
import * as NetAddress from "effect/net/NetAddress";

import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as McpHttpServer from "../src/mcp/McpHttpServer.ts";
import * as McpSessionRegistry from "../src/mcp/McpSessionRegistry.ts";
import * as ProjectionStore from "../src/orchestration-v2/ProjectionStore.ts";
import * as OrtresdMcpCallers from "../src/ortresd/OrtresdMcpCallers.ts";
import * as OrtresdThreadCredentials from "../src/ortresd/OrtresdThreadCredentials.ts";
import * as PullRequestService from "../src/pullRequest/PullRequestService.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-thread-credentials-golden.ts <output.json>");
}
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
/** What the port repeats. `{{name}}` stands for a value that differs in every run. */
type Step =
  | { readonly passes: number }
  | { readonly settings: ServerSettingsPatch }
  | {
      readonly step: string;
      readonly tag: "orchestrationCredentials" | "mcpCaller";
      readonly payload: Json;
      /** Names JSON pointers into the answer. */
      readonly keep: Readonly<Record<string, string>>;
      /** Absent when the handler dies. */
      readonly answer?: unknown;
    }
  | {
      readonly step: string;
      readonly headers: Readonly<Record<string, string>>;
      readonly status: number;
      readonly answered: Readonly<Record<string, string>>;
      readonly body: string;
    };

const HOUR = 60 * 60 * 1_000;
const DAY = 24 * HOUR;
const local = InferenceServerId.make("local");
const off = InferenceServerId.make("off");
const server = { baseUrl: "http://127.0.0.1:1234/v1", apiKey: "saved-key", enabled: true };

let now = 1_000;
const layerRegistry = Layer.effect(
  McpSessionRegistry.McpSessionRegistry,
  McpSessionRegistry.__testing.make({ now: () => now }),
).pipe(
  Layer.provide(
    Layer.mergeAll(
      Layer.succeed(HttpServer.HttpServer, {
        address: NetAddress.inetAddressFromIpStringUnsafe("0.0.0.0", 43123),
        serve: (() => Effect.void) as HttpServer.HttpServer["Service"]["serve"],
      }),
      Layer.succeed(ServerEnvironment.ServerEnvironment, {
        getEnvironmentId: Effect.succeed(EnvironmentId.make("environment-1")),
        getDescriptor: Effect.die("unused"),
      }),
    ),
  ),
);
const layerForges = Layer.mergeAll(
  Layer.mock(PullRequestService.PullRequestService)({
    servesProject: (projectId) => Effect.succeed(projectId === "project-forge"),
  }),
  Layer.mock(ProjectionStore.ProjectionStoreV2)({
    getThreadShell: (threadId) =>
      threadId === "thread-gone"
        ? Effect.succeed(null)
        : threadId === "thread-unread"
          ? Effect.fail({ _tag: "unread" } as never)
          : Effect.succeed({
              projectId: threadId === "thread-forge" ? "project-forge" : "project-plain",
            } as never),
  }),
);
const layerServices = OrtresdThreadCredentials.layerRegister.pipe(
  Layer.provideMerge(
    Layer.mergeAll(
      OrtresdThreadCredentials.layer,
      OrtresdMcpCallers.layer,
      layerRegistry,
      layerForges,
      ServerSettings.layerTest({
        inferenceServers: { [local]: server, [off]: { ...server, enabled: false } },
      }),
    ),
  ),
);

type Services =
  | OrtresdMcpCallers.OrtresdMcpCallers
  | OrtresdThreadCredentials.OrtresdThreadCredentials
  | ServerSettings.ServerSettingsService;
let live = Context.empty() as Context.Context<Services>;
const layerRoutes = Layer.mergeAll(
  Layer.effectDiscard(
    Effect.context<Services>().pipe(
      Effect.tap((context) =>
        Effect.sync(() => {
          live = context;
        }),
      ),
    ),
  ),
  McpHttpServer.layerMcpTransport(Layer.empty),
).pipe(
  Layer.provide(layerServices),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  // Refusals are logged on purpose here, and the log is no part of the recording.
  Layer.provide(Logger.layer([])),
);

const random = await Effect.runPromise(
  SecureRandom.SecureRandom.pipe(Effect.provide(SecureRandom.layerWebCrypto)),
);
const web = HttpRouter.toWebHandler(layerRoutes, { disableLogger: true });
const context = Context.make(SecureRandom.SecureRandom, random);

const steps: Array<Step> = [];
const names = new Map<string, string>();
const fill = <A>(value: A): A =>
  JSON.parse(
    JSON.stringify(value).replace(/\{\{(\w+)\}\}/gu, (_, name: string) => {
      const found = names.get(name);
      if (found === undefined) throw new Error(`Nothing is named ${name}.`);
      return found;
    }),
  ) as A;
const mask = (value: unknown): unknown =>
  JSON.parse(
    [...names].reduce(
      (text, [name, found]) => text.replaceAll(found, `{{${name}}}`),
      JSON.stringify(value),
    ),
  );
const pointer = (value: unknown, path: string) =>
  path
    .slice(1)
    .split("/")
    .reduce<any>((inner, key) => inner?.[key], value);

const ask = async (
  step: string,
  tag: "orchestrationCredentials" | "mcpCaller",
  payload: Json,
  keep: Readonly<Record<string, string>> = {},
) => {
  const handler =
    tag === "mcpCaller"
      ? OrtresdMcpCallers.makeHandlers.pipe(Effect.map((handlers) => handlers.mcpCaller))
      : OrtresdThreadCredentials.makeHandlers.pipe(
          Effect.map((handlers) => handlers.orchestrationCredentials),
        );
  const exit = await Effect.runPromiseExit(
    handler.pipe(
      Effect.flatMap((answer) => answer(fill(payload)) as Effect.Effect<unknown>),
      Effect.provideContext(live),
    ),
  );
  if (Exit.isFailure(exit)) {
    steps.push({ step, tag, payload, keep });
    return;
  }
  for (const [name, path] of Object.entries(keep)) {
    const value = pointer(exit.value, path);
    if (typeof value !== "string") throw new Error(`${step} answered no ${path}`);
    names.set(name, value.replace(/^Bearer /u, ""));
  }
  steps.push({ step, tag, payload, keep, answer: mask(exit.value) });
};
const credentials = (step: string, payload: Json, keep?: Readonly<Record<string, string>>) =>
  ask(step, "orchestrationCredentials", payload, keep);
const caller = (step: string, headers: Readonly<Record<string, string>>, method = "POST") =>
  ask(step, "mcpCaller", { method, headers });
/** What `/mcp` answers a request that `mcpCaller` names nobody for. */
const refusal = async (step: string, headers: Readonly<Record<string, string>>) => {
  const response = await web.handler(
    new Request("http://127.0.0.1/mcp", { method: "POST", headers, body: "{}" }),
    context as never,
  );
  steps.push({
    step,
    headers,
    status: response.status,
    answered: Object.fromEntries(
      [...response.headers].filter(([name]) => name !== "content-length"),
    ),
    body: await response.text(),
  });
};
const passes = (milliseconds: number) => {
  now += milliseconds;
  steps.push({ passes: milliseconds });
};
const settings = async (change: ServerSettingsPatch) => {
  await Effect.runPromise(
    ServerSettings.ServerSettingsService.pipe(
      Effect.flatMap((service) => service.updateSettings(change)),
      Effect.provideContext(live),
    ),
  );
  steps.push({ settings: change });
};

const issue = (name: string, more: Json = {}) =>
  credentials(
    `issue.${name}`,
    {
      op: "issue",
      threadId: `thread-${name}`,
      providerInstanceId: "replay",
      browserToolsAvailable: false,
      capabilities: ["orchestration"],
      subagent: false,
      inferenceServerId: null,
      ...more,
    },
    {
      [name]: "/authorizationHeader",
      [`${name}Session`]: "/providerSessionId",
      ...(more.inferenceServerId === local
        ? { [`${name}Gateway`]: "/inferenceGateway/token" }
        : {}),
    },
  );
const bearer = (name: string) => ({ authorization: `Bearer {{${name}}}` });

try {
  // Builds the routes, which register who answers.
  await web.handler(new Request("http://127.0.0.1/mcp", { method: "POST" }), context as never);

  await issue("forge", { capabilities: ["preview", "team-member", "server-instructions"] });
  await issue("plain", { subagent: true, browserToolsAvailable: true, capabilities: [] });
  await issue("gone", { capabilities: ["device", "background-wait"] });
  await issue("unread");
  await issue("linked", { inferenceServerId: local });
  await issue("off", { inferenceServerId: off });
  await issue("unlinked", { inferenceServerId: "missing" });
  for (const [name, payload] of [
    ["capability", { capabilities: ["everything"] }],
    ["thread", { threadId: 1 }],
    ["server", { inferenceServerId: 1 }],
    ["subagent", { subagent: null }],
  ] as const) {
    await credentials(`malformed.${name}`, {
      op: "issue",
      threadId: ThreadId.make("thread-malformed"),
      providerInstanceId: "replay",
      browserToolsAvailable: false,
      capabilities: [],
      subagent: false,
      inferenceServerId: null,
      ...payload,
    });
  }
  await credentials("malformed.op", { op: "revokeAll" });
  await credentials("malformed.token", { op: "resolve" });

  for (const name of ["forge", "plain", "linkedGateway", "forgeSession"]) {
    await credentials(`resolve.${name}`, { op: "resolve", token: `{{${name}}}` });
    await credentials(`resolveInference.${name}`, {
      op: "resolveInference",
      token: `{{${name}}}`,
    });
  }
  await credentials("resolve.empty", { op: "resolve", token: "" });

  for (const name of ["forge", "plain", "gone", "unread", "linkedGateway"]) {
    await caller(`caller.${name}`, { ...bearer(name), host: "127.0.0.1:43123" });
  }
  await caller("caller.none", { host: "127.0.0.1:43123" });
  await caller("caller.unknown", { authorization: "Bearer unknown" });
  await caller("caller.empty", { authorization: "Bearer " });
  await caller("caller.basic", { authorization: "Basic {{forge}}" });
  await caller("caller.lowercase", { authorization: "bearer {{forge}}" });
  await caller("caller.spaces", { authorization: "Bearer   {{forge}}  " });
  await caller("caller.noHost", bearer("forge"), "DELETE");
  await caller("caller.badHost", { ...bearer("forge"), host: "not a host" });
  await caller("caller.secure", {
    ...bearer("forge"),
    host: "box.example.test:443",
    "x-forwarded-proto": "https",
  });
  // Both are of a client only.
  await caller("caller.headers", {
    ...bearer("forge"),
    host: "127.0.0.1",
    "t3-mode-limit": "everything",
    "t3-sender-thread": "environment-2/thread-2/Title",
  });
  await ask("caller.malformed.headers", "mcpCaller", { method: "POST", headers: { host: 1 } });
  await ask("caller.malformed.method", "mcpCaller", { headers: {} });

  await refusal("refusal.none", {});
  await refusal("refusal.empty", { authorization: "Bearer" });
  await refusal("refusal.basic", { authorization: "Basic unknown" });
  await refusal("refusal.unknown", { authorization: "Bearer unknown" });

  await settings({ linkedEnvironmentsEnabled: true });
  await caller("switched.links", bearer("forge"));
  await settings({ linkedEnvironmentsEnabled: false, workflowsEnabled: true });
  await caller("switched.workflows", bearer("forge"));

  const routed = (step: string) =>
    credentials(step, { op: "resolveInference", token: "{{linkedGateway}}" });
  await settings({ inferenceServers: { [local]: { ...server, enabled: false } } });
  await routed("routes.disabled");
  await settings({ inferenceServers: { [local]: { ...server, apiKey: "new-key" } } });
  await routed("routes.key");
  await settings({
    inferenceServers: { [local]: { ...server, baseUrl: "http://127.0.0.1:4321/v1" } },
  });
  await routed("routes.url");
  await settings({ inferenceServers: { [local]: { ...server, fallbackServerId: off } } });
  await routed("routes.fallback");
  await settings({ inferenceServers: { [local]: null } });
  await routed("routes.removed");
  await settings({ inferenceServers: { [local]: server } });
  await routed("routes.back");

  const resolves = (step: string, name: string) =>
    credentials(step, { op: "resolve", token: `{{${name}}}` });
  passes(DAY - HOUR);
  await resolves("alive.used", "forge");
  await credentials("alive.touch", { op: "touch", threadId: "thread-plain" });
  passes(HOUR);
  await resolves("alive.atTheEnd", "gone");
  await resolves("alive.after", "unread");
  passes(1);
  await caller("idle.expired", bearer("linked"));
  await routed("idle.gateway");
  await resolves("idle.used", "forge");
  await resolves("idle.touched", "plain");
  await credentials("idle.touch", { op: "touch", threadId: "thread-linked" });
  await resolves("idle.back", "linked");
  await routed("idle.gateway.back");

  await credentials("revoke.session", {
    op: "revokeProviderSession",
    providerSessionId: "{{linkedSession}}",
  });
  await resolves("revoked.session", "linked");
  await routed("revoked.gateway");
  await credentials("revoked.touch", { op: "touch", threadId: "thread-linked" });
  await resolves("revoked.session.still", "linked");
  await credentials("revoke.thread", { op: "revokeThread", threadId: "thread-forge" });
  await caller("revoked.thread", bearer("forge"));
  await resolves("revoked.other", "plain");
  await credentials("revoke.unknown", { op: "revokeThread", threadId: "thread-unknown" });
} finally {
  await web.dispose();
}

const recorded = JSON.stringify(steps, null, 1);
for (const [name, value] of names) {
  if (recorded.includes(value)) throw new Error(`The recording holds the value of ${name}.`);
}
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${recorded}\n`);
console.log(`${steps.length} steps`);
