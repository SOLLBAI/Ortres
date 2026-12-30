import * as NodeTls from "node:tls";

import { assert, it } from "@effect/vitest";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Stream from "effect/Stream";
import { HttpRouter, HttpServer, HttpServerRequest, HttpServerResponse } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as EffectWorker from "../orchestration-v2/EffectWorker.ts";
import * as ServerConfig from "../config.ts";
import { environmentRefreshes } from "../os-jank.ts";
import * as DeviceService from "../device/DeviceService.ts";
import * as ResourceCleanupService from "../orchestration-v2/ResourceCleanupService.ts";
import * as PreviewManager from "../preview/Manager.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as TerminalManager from "../terminal/Manager.ts";

const SECRET = "sidecar-secret";
const failingAttachment = "thread-1-00000000-0000-4000-8000-0000000000fa-pdf";
const nativeAttachment = "thread-1-00000000-0000-4000-8000-0000000000dd-pdf";
let completedAttempt: Deferred.Deferred<number> | undefined;
type SentEnvironment = {
  readonly variables: Readonly<Record<string, string>>;
  readonly certificates: string;
};
let sentEnvironments: Queue.Queue<SentEnvironment> | undefined;

const handlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
  ...OrtresdInternalTestkit.tableDeferrals,
  "internal.orchestration.cleanupAttachments": ({ attachmentIds }) =>
    attachmentIds[0] === failingAttachment
      ? Effect.fail({ attachmentId: failingAttachment, message: "disk error" })
      : attachmentIds.length === 1 && attachmentIds[0] === nativeAttachment
        ? Effect.succeed(null)
        : Effect.die({ _tag: "OrtresdDefer" }),
  "internal.orchestration.scheduleEffectWork": () =>
    Stream.concat(Stream.succeed({ id: 42 }), Stream.never),
  "internal.orchestration.finishEffectAttempt": ({ id }) =>
    completedAttempt === undefined
      ? Effect.succeed(null)
      : Deferred.succeed(completedAttempt, id).pipe(Effect.as(null)),
  "internal.ping": () => Effect.succeed("pong" as const),
  "internal.host.environment": (environment) =>
    sentEnvironments === undefined
      ? Effect.succeed(null)
      : Queue.offer(sentEnvironments, environment).pipe(Effect.as(null)),
  "internal.ticks": ({ count }) => Stream.range(0, count - 1),
  "internal.vcs.streamBranchStatus": () => Stream.make({ refName: "main", isRepo: true }),
  "internal.vcs.refreshBranchStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.streamBranchChanges": () => Stream.make({ cwd: "/repo", refName: "main" }),
  "internal.vcs.readLocalStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.readRemoteDetails": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.readRemoteStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.streamStatus": () => Stream.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.getStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshLocalStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshPullRequestStatus": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.vcs.refreshAfterCheckout": () => Effect.die({ _tag: "OrtresdDefer" }),
  "internal.projects.forgetRepositoryIdentities": () => Effect.succeed(null),
  "internal.lifecycle.publish": () => Effect.succeed(null),
  "internal.vcs.nodeRequests": () => Stream.never,
  "internal.vcs.answer": () => Effect.succeed(null),
});

/** Stands in for ortresd's internal listener, secret check included. */
const fakeOrtresd = HttpRouter.add(
  "GET",
  "/internal",
  Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest;
    if (request.headers["x-ortres-sidecar"] !== SECRET) {
      return HttpServerResponse.empty({ status: 401 });
    }
    const upgrade = yield* RpcServer.toHttpEffectWebsocket(OrtresdInternal.OrtresdInternalRpcs);
    return yield* upgrade;
  }).pipe(Effect.provide(Layer.mergeAll(handlers, RpcSerialization.layerJson))),
);

const listen = Effect.gen(function* () {
  const services = yield* Layer.build(
    HttpRouter.serve(fakeOrtresd, { disableListenLog: true }).pipe(
      Layer.provideMerge(NodeHttpServer.layerTest),
    ),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return `${origin.replace(/^http/, "ws")}/internal`;
});

const connect = (url: string, secret: string) =>
  Layer.build(OrtresdInternal.layer({ url, secret: Redacted.make(secret) })).pipe(
    Effect.map((services) => Context.get(services, OrtresdInternal.OrtresdInternal)),
  );

it.live("calls ortresd's internal methods over one socket", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    assert.strictEqual(yield* client["internal.ping"](), "pong");
    const ticks = yield* Stream.runCollect(client["internal.ticks"]({ count: 3 }));
    assert.deepStrictEqual(Array.from(ticks), [0, 1, 2]);
  }).pipe(Effect.scoped),
);

it.live("uses ortresd for cleanup and removes files locally when it defers or fails", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    const config = yield* ServerConfig.ServerConfig;
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const cleanup = yield* ResourceCleanupService.ResourceCleanupService.pipe(
      Effect.provide(ResourceCleanupService.layer),
      Effect.provideService(OrtresdInternal.OrtresdInternal, client),
      Effect.provide(
        Layer.mergeAll(
          Layer.mock(TerminalManager.TerminalManager, {}),
          Layer.mock(PreviewManager.PreviewManager, {}),
          Layer.mock(DeviceService.DeviceService, {}),
          Layer.mock(ScheduledTaskService.ScheduledTaskService, {}),
        ),
      ),
    );
    const deferredAttachment = "thread-1-00000000-0000-4000-8000-0000000000ed-pdf";
    const nativeFile = path.join(config.attachmentsDir, `${nativeAttachment}.pdf`);
    const deferredFile = path.join(config.attachmentsDir, `${deferredAttachment}.pdf`);
    yield* fs.writeFileString(nativeFile, "test");
    yield* fs.writeFileString(deferredFile, "test");
    yield* cleanup.cleanupAttachments([nativeAttachment]);
    assert.isTrue(yield* fs.exists(nativeFile));
    yield* cleanup.cleanupAttachments([deferredAttachment]);
    assert.isFalse(yield* fs.exists(deferredFile));
    const failingFile = path.join(config.attachmentsDir, `${failingAttachment}.pdf`);
    yield* fs.writeFileString(failingFile, "test");
    yield* cleanup.cleanupAttachments([failingAttachment]);
    assert.isFalse(yield* fs.exists(failingFile));
  }).pipe(
    Effect.provide(
      ServerConfig.layerTest(process.cwd(), { prefix: "ortres-native-cleanup-" }).pipe(
        Layer.provideMerge(NodeServices.layer),
      ),
    ),
    Effect.scoped,
  ),
);

it.live("executes and acknowledges the worker attempts scheduled by ortresd", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    const completed = yield* Deferred.make<number>();
    completedAttempt = completed;
    let calls = 0;
    const worker = Layer.mock(EffectWorker.OrchestrationEffectWorkerV2, {
      awaitWork: Effect.never,
      runOnce: (limits) =>
        Effect.sync(() => {
          assert.deepEqual(limits, { maxRunningTitleGenerations: 3 });
          calls += 1;
          return true;
        }),
    });
    yield* EffectWorker.runOrtresdDaemon.pipe(
      Effect.provide(worker),
      Effect.provideService(OrtresdInternal.OrtresdInternal, client),
      Effect.forkScoped,
    );
    assert.equal(yield* Deferred.await(completed).pipe(Effect.timeout("2 seconds")), 42);
    assert.equal(calls, 1);
  }).pipe(
    Effect.scoped,
    Effect.ensuring(
      Effect.sync(() => {
        completedAttempt = undefined;
      }),
    ),
  ),
);

it.live("runs effects itself once ortresd stops taking their results", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    const nodeClaimed = yield* Deferred.make<void>();
    let calls = 0;
    const worker = Layer.mock(EffectWorker.OrchestrationEffectWorkerV2, {
      awaitWork: Effect.never,
      runOnce: () =>
        Effect.suspend(() => {
          calls += 1;
          return calls === 1
            ? Effect.succeed(true)
            : Deferred.succeed(nodeClaimed, undefined).pipe(Effect.andThen(Effect.never));
        }),
    });
    yield* EffectWorker.runOrtresdDaemon.pipe(
      Effect.provide(worker),
      Effect.provideService(OrtresdInternal.OrtresdInternal, {
        ...client,
        "internal.orchestration.finishEffectAttempt": () => Effect.never,
      } as unknown as typeof client),
      Effect.forkScoped,
    );
    yield* Deferred.await(nodeClaimed).pipe(Effect.timeout("5 seconds"));
  }).pipe(Effect.scoped),
);

it.live("tells a deferral from other failures", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, SECRET);
    const branches = yield* Stream.runCollect(
      client["internal.vcs.streamBranchStatus"]({ cwd: "/repo" }),
    );
    assert.deepStrictEqual(Array.from(branches), [{ refName: "main", isRepo: true }]);
    const refreshed = yield* client["internal.vcs.refreshBranchStatus"]({ cwd: "/repo" }).pipe(
      Effect.exit,
    );
    assert.isTrue(refreshed._tag === "Failure" && OrtresdInternal.isDeferral(refreshed.cause));
    assert.isFalse(OrtresdInternal.isDeferral(Cause.die("other")));
  }).pipe(Effect.scoped),
);

it.live("is refused without the sidecar secret", () =>
  Effect.gen(function* () {
    const client = yield* connect(yield* listen, "guess");
    const ping = yield* client["internal.ping"]().pipe(Effect.timeout("2 seconds"), Effect.exit);
    assert.isTrue(ping._tag === "Failure");
  }).pipe(Effect.scoped),
);

it.live("sends ortresd the repaired environment at start and after each refresh", () =>
  Effect.gen(function* () {
    const sent = yield* Queue.unbounded<SentEnvironment>();
    sentEnvironments = sent;
    const env: NodeJS.ProcessEnv = { Path: "/first", JAVA_HOME: "/jdk", API_TOKEN: "secret" };
    yield* connect(yield* listen, SECRET).pipe(Effect.provideService(HostProcess.Environment, env));
    assert.deepStrictEqual(yield* Queue.take(sent), {
      variables: { PATH: "/first", JAVA_HOME: "/jdk" },
      certificates: "",
    });
    const trusted = NodeTls.getCACertificates("default");
    yield* Effect.addFinalizer(() => Effect.sync(() => NodeTls.setDefaultCACertificates(trusted)));
    const fs = yield* FileSystem.FileSystem;
    const file = yield* (yield* Path.Path).fromFileUrl(
      new URL("../peer/fixtures/localhost-cert.pem", import.meta.url),
    );
    const extra = (yield* fs.readFileString(file)).trim();
    NodeTls.setDefaultCACertificates([NodeTls.rootCertificates[0]!, extra]);
    env.NODE_EXTRA_CA_CERTS = "/extra.pem";
    env.Path = "/second";
    yield* PubSub.publish(environmentRefreshes, undefined);
    const second = yield* Queue.take(sent);
    assert.strictEqual(second.variables.PATH, "/second");
    assert.strictEqual(second.certificates.trim(), extra);
  }).pipe(
    Effect.ensuring(Effect.sync(() => (sentEnvironments = undefined))),
    Effect.scoped,
    Effect.provide(NodeServices.layer),
  ),
);
