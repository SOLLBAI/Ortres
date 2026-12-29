import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import { HttpClient, HttpServer } from "effect/http";
import * as Layer from "effect/Layer";
import * as NetAddress from "effect/net/NetAddress";
import * as Path from "effect/Path";
import { ChildProcessSpawner } from "effect/process";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";

import { AuthOwner, layerByOwner } from "../auth/AuthOwner.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as CloudLink from "../cloud/CloudLink.ts";
import * as CloudConfig from "../cloud/config.ts";
import * as ConnectReachability from "../cloud/ConnectReachability.ts";
import * as ManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import * as ServerConfig from "../config.ts";
import * as AgentAwarenessRelay from "../relay/AgentAwarenessRelay.ts";
import * as ServerActivation from "../serverActivation.ts";
import * as OrtresdAuth from "./OrtresdAuth.ts";
import * as OrtresdConnect from "./OrtresdConnect.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";

type Handlers = NonNullable<Parameters<typeof OrtresdInternalTestkit.serveFake>[2]>;

const STORED_LINK = {
  [CloudConfig.RELAY_URL_SECRET]: "https://relay.example.test",
  [CloudConfig.RELAY_ENVIRONMENT_CREDENTIAL_SECRET]: "s3cret",
  [CloudConfig.CLOUD_LINKED_USER_ID]: "user-1",
  [CloudConfig.CLOUD_ENDPOINT_RUNTIME_CONFIG]: JSON.stringify({
    providerKind: "cloudflare_tunnel",
    connectorToken: "s3cret",
  }),
  "cloud-cli-desired-link": "managed",
};

/** Connect as a server with a stored link has it beside an ortresd that answers `handlers`. */
const start = Effect.fn("start")(function* (handlers: Handlers) {
  const ortresd = yield* OrtresdInternalTestkit.serveFake(
    {},
    {},
    {
      // A defect in the fake ends every call on its socket.
      "internal.connect.tunnelConnected": () => Stream.never,
      "internal.connect.catchUps": () => Stream.never,
      "internal.connect.start": () => Effect.succeed(null),
      "internal.connect.stop": () => Effect.succeed(null),
      ...handlers,
    },
  );
  const base = yield* Layer.build(
    ServerSecretStore.layer.pipe(
      Layer.provideMerge(ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-connect-" })),
      Layer.provideMerge(SecureRandom.layerWebCrypto),
      Layer.provideMerge(NodeServices.layer),
    ),
  );
  const secrets = Context.get(base, ServerSecretStore.ServerSecretStore);
  const { secretsDir } = Context.get(base, ServerConfig.ServerConfig);
  for (const [name, value] of Object.entries(STORED_LINK)) {
    yield* secrets.set(name, new TextEncoder().encode(value));
  }
  yield* OrtresdAuth.leaveSecrets(secretsDir);
  const readSecrets = Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const names = yield* fs.readDirectory(secretsDir);
    return yield* Effect.forEach(names.toSorted(), (name) =>
      Effect.map(fs.readFileString(path.join(secretsDir, name)), (text) => [name, text] as const),
    );
  }).pipe(Effect.provideContext(base));

  /** What this server did itself: programs it started and requests it sent. */
  const own: Array<string> = [];
  const catchUps = yield* Queue.unbounded<void>();
  const activation = yield* Deferred.make<void>();
  const parked = yield* Deferred.make<void>();
  const running = yield* Scope.fork(yield* Effect.scope);
  const services = yield* Layer.build(
    Layer.mergeAll(
      OrtresdConnect.layerRuntime,
      OrtresdConnect.layerLink,
      OrtresdConnect.layerStart(Deferred.succeed(parked, undefined).pipe(Effect.asVoid)),
    ).pipe(
      Layer.provide(
        Layer.mergeAll(
          Layer.succeedContext(base),
          Layer.succeed(ServerActivation.ServerActivation, Deferred.await(activation)),
          Layer.mock(AgentAwarenessRelay.AgentAwarenessRelay)({
            requestCatchUp: () => Queue.offer(catchUps, undefined).pipe(Effect.asVoid),
          }),
          Layer.succeed(
            HttpServer.HttpServer,
            HttpServer.HttpServer.of({
              address: NetAddress.inetAddressFromIpStringUnsafe("127.0.0.1", 4321),
              serve: (() => Effect.void) as HttpServer.HttpServer["Service"]["serve"],
            }),
          ),
          Layer.succeed(
            HttpClient.HttpClient,
            HttpClient.make((request) => {
              own.push(request.url);
              return Effect.die("a request");
            }),
          ),
          Layer.succeed(
            ChildProcessSpawner.ChildProcessSpawner,
            ChildProcessSpawner.make(() => {
              own.push("spawn");
              return Effect.die("a program");
            }),
          ),
          ConfigProvider.layer(ConfigProvider.fromEnv({ env: ortresd.environment })),
        ),
      ),
    ),
  ).pipe(Scope.provide(running));
  return {
    runtime: Context.get(services, ManagedEndpointRuntime.CloudManagedEndpointRuntime),
    link: Context.get(services, CloudLink.CloudLink),
    reachability: Context.get(services, ConnectReachability.ConnectReachability),
    activate: Deferred.succeed(activation, undefined),
    parked: Deferred.await(parked),
    stop: Scope.close(running, Exit.void),
    readSecrets,
    catchUps,
    own,
  };
});

describe("OrtresdConnect", () => {
  it.live("has ortresd run the stored link of the active server, and does nothing itself", () =>
    Effect.gen(function* () {
      const asked = yield* Queue.unbounded<unknown>();
      const server = yield* start({
        "internal.connect.start": (input) => Queue.offer(asked, input).pipe(Effect.as(null)),
        "internal.connect.stop": () => Queue.offer(asked, "stop").pipe(Effect.as(null)),
        "internal.connect.catchUps": () => Stream.concat(Stream.make(null), Stream.never),
        "internal.connect.tunnelConnected": () => Stream.concat(Stream.make(null), Stream.never),
      });
      const before = yield* server.readSecrets;
      yield* server.parked;
      yield* Queue.take(server.catchUps);
      yield* server.runtime.tunnelConnected.pipe(Stream.take(1), Stream.runDrain);
      assert.strictEqual(yield* Queue.size(asked), 0);

      yield* server.activate;
      assert.deepStrictEqual(yield* Queue.take(asked), { localOrigin: "http://127.0.0.1:4321" });
      yield* server.stop;
      assert.strictEqual(yield* Queue.take(asked), "stop");

      assert.strictEqual(before.length, Object.keys(STORED_LINK).length);
      assert.deepStrictEqual(yield* server.readSecrets, before);
      assert.deepStrictEqual(server.own, []);
    }).pipe(Effect.scoped),
  );

  it.live("does not stop the tunnel of the active server when a standby ends", () =>
    Effect.gen(function* () {
      const asked: Array<string> = [];
      const server = yield* start({
        "internal.connect.start": () => Effect.sync(() => (asked.push("start"), null)),
        "internal.connect.stop": () => Effect.sync(() => (asked.push("stop"), null)),
      });
      yield* server.parked;
      yield* server.stop;
      assert.deepStrictEqual(asked, []);
    }).pipe(Effect.scoped),
  );

  it.live("knows the tunnel only from ortresd, and no tunnel without its answer", () =>
    Effect.gen(function* () {
      const facts = {
        pid: 7,
        readyConnections: 4,
        hostname: "a.example.test",
        origin: "http://127.0.0.1:4321",
        protocol: null,
      };
      const answering = yield* start({
        "internal.connect.inspectConnector": () => Effect.succeed(facts),
      });
      assert.deepStrictEqual(yield* answering.runtime.inspectConnector, facts);
      const silent = yield* start({});
      assert.isNull(yield* silent.runtime.inspectConnector);
      assert.deepStrictEqual([...answering.own, ...silent.own], []);
    }).pipe(Effect.scoped),
  );

  it.live("refuses to link, sign or run a tunnel here", () =>
    Effect.gen(function* () {
      const { link, reachability, runtime, own } = yield* start({});
      const exits: ReadonlyArray<Exit.Exit<unknown, object>> = [
        yield* Effect.exit(link.linkState()),
        yield* Effect.exit(link.unlink()),
        yield* Effect.exit(link.releaseManagedTunnelOnShutdown()),
        yield* Effect.exit(link.recoverManagedTunnel("http://127.0.0.1:4321")),
        yield* Effect.exit(reachability.check),
        yield* Effect.exit(reachability.latest),
        yield* Effect.exit(runtime.applyConfig(null)),
      ];
      for (const exit of exits) {
        assert.isTrue(Exit.isFailure(exit));
        if (Exit.isFailure(exit)) assert.include(Cause.pretty(exit.cause), "ortresd owns");
      }
      assert.deepStrictEqual(own, []);
    }).pipe(Effect.scoped),
  );

  it.effect("leaves the tunnel in this server while it signs clients in", () =>
    Effect.gen(function* () {
      const layerNode = Layer.mock(ManagedEndpointRuntime.CloudManagedEndpointRuntime)({
        inspectConnector: Effect.succeed(null),
        tunnelConnected: Stream.never,
      });
      // The layer of ortresd dies without one, so this shows that it is not built.
      const layer = layerByOwner(layerNode, OrtresdConnect.layerRuntime).pipe(
        Layer.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: {} }))),
      );
      assert.isTrue(Exit.isSuccess(yield* Effect.exit(Layer.build(layer))));
      const taken = Layer.build(layer).pipe(Effect.provideService(AuthOwner, "ortresd"));
      assert.isTrue(Exit.isFailure(yield* Effect.exit(taken)));
    }).pipe(Effect.scoped),
  );
});
