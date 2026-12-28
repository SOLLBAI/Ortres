import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { EnvironmentId, InferenceServerId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { HttpServer } from "effect/http";
import * as NetAddress from "effect/net/NetAddress";

import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as McpSessionRegistry from "../mcp/McpSessionRegistry.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdThreadCredentials from "./OrtresdThreadCredentials.ts";

const serverId = InferenceServerId.make("local");
const server = { baseUrl: "http://localhost:1234/v1", apiKey: "saved-key", enabled: true };

const layerRegistry = McpSessionRegistry.layer.pipe(
  Layer.provide(
    Layer.mergeAll(
      Layer.succeed(HttpServer.HttpServer, {
        address: NetAddress.inetAddressFromIpStringUnsafe("127.0.0.1", 43123),
        serve: (() => Effect.void) as HttpServer.HttpServer["Service"]["serve"],
      }),
      Layer.succeed(ServerEnvironment.ServerEnvironment, {
        getEnvironmentId: Effect.succeed(EnvironmentId.make("environment-1")),
        getDescriptor: Effect.die("unused"),
      }),
      NodeServices.layer,
      NodeCrypto.layer,
    ),
  ),
);

const layerTest = OrtresdThreadCredentials.layerRegister.pipe(
  Layer.provideMerge(Layer.mergeAll(OrtresdThreadCredentials.layer, layerRegistry)),
  Layer.provideMerge(Settings.layerTest({ inferenceServers: { [serverId]: server } })),
);

const issue = {
  op: "issue",
  threadId: "thread-1",
  providerInstanceId: "replay",
  browserToolsAvailable: false,
  capabilities: ["orchestration"],
  subagent: false,
  inferenceServerId: "local",
};

interface Issued {
  readonly authorizationHeader: string;
  readonly inferenceGateway: { readonly token: string } | null;
}

it.effect("issues, resolves and revokes the credentials ortresd's threads use", () =>
  Effect.gen(function* () {
    const { orchestrationCredentials: ask } = yield* OrtresdThreadCredentials.makeHandlers;
    const issued = (yield* ask(issue)) as Issued;
    assert.notInclude(JSON.stringify(issued), "saved-key");
    const token = issued.authorizationHeader.replace("Bearer ", "");
    const resolved: unknown = yield* ask({ op: "resolve", token });
    assert.deepEqual(resolved, {
      threadId: "thread-1",
      providerInstanceId: "replay",
      subagent: false,
      capabilities: ["orchestration", "worktree", "pull-requests", "issues"],
    });
    assert.strictEqual(yield* ask({ op: "revokeThread", threadId: "thread-1" }), null);
    assert.strictEqual(yield* ask({ op: "resolve", token }), null);
  }).pipe(Effect.provide(layerTest)),
);

it.effect("sees that a changed key no longer routes where the credential does", () =>
  Effect.gen(function* () {
    const { orchestrationCredentials: ask } = yield* OrtresdThreadCredentials.makeHandlers;
    const settings = yield* Settings.ServerSettingsService;
    const { inferenceGateway } = (yield* ask(issue)) as Issued;
    const resolve = ask({ op: "resolveInference", token: inferenceGateway?.token });
    assert.deepEqual(yield* resolve, { serverId, routesToServer: true });
    yield* settings.updateSettings({
      inferenceServers: { [serverId]: { ...server, apiKey: "new-key" } },
    });
    assert.deepEqual(yield* resolve, { serverId, routesToServer: false });
  }).pipe(Effect.provide(layerTest)),
);
