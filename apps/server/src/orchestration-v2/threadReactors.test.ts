import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { DEFAULT_SERVER_SETTINGS } from "@ortres/contracts";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as SecureRandom from "effect/crypto/SecureRandom";

import * as ServerConfig from "../config.ts";
import * as GitManager from "../git/GitManager.ts";
import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as OrtresdInternalTestkit from "../ortresd/OrtresdInternalTestkit.ts";
import * as OrtresdThreads from "../ortresd/OrtresdThreads.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ProjectSetupScriptRunner from "../project/ProjectSetupScriptRunner.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import { ServerActivation } from "../serverActivation.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TerminalManager from "../terminal/Manager.ts";
import * as VcsStatusBroadcaster from "../vcs/VcsStatusBroadcaster.ts";
import * as EventSink from "./EventSink.ts";
import * as Orchestrator from "./Orchestrator.ts";
import * as ProjectStore from "./ProjectStore.ts";
import * as ProviderRuntimeRecoveryService from "./ProviderRuntimeRecoveryService.ts";
import * as RuntimeLayer from "./runtimeLayer.ts";
import * as ThreadManagementService from "./ThreadManagementService.ts";
import * as ThreadReactors from "./threadReactors.ts";
import { ThreadsOwner } from "./ThreadsOwner.ts";

/** What every reactor of this server follows, recording who asks for it. */
const hostServices = (followed: Array<string>) => {
  const follow = (what: string) => {
    followed.push(what);
    return Stream.never;
  };
  const subscribe = <A>() => Effect.flatMap(PubSub.unbounded<A>(), PubSub.subscribe);
  return Layer.mergeAll(
    Layer.succeed(Orchestrator.OrchestratorV2, {
      get streamDomainEvents() {
        return follow("events");
      },
    } as never),
    Layer.succeed(VcsStatusBroadcaster.VcsStatusBroadcaster, {
      get streamBranchChanges() {
        return follow("branches");
      },
    } as never),
    Layer.mock(ServerSettings.ServerSettingsService)({
      getSettings: Effect.succeed(DEFAULT_SERVER_SETTINGS),
      subscribeChanges: Effect.succeed(Stream.never),
      streamChanges: Stream.never,
    }),
    Layer.mock(PullRequestService.PullRequestService)({
      subscribeMerges: Effect.succeed(Stream.never),
      subscribeStateChanges: subscribe(),
      subscribeRefreshes: Stream.never,
    } as never),
    Layer.mock(GitManager.GitManager)({
      subscribePullRequestStateChanges: subscribe(),
    } as never),
    Layer.mock(GitWorkflowService.GitWorkflowService)({}),
    Layer.mock(ThreadManagementService.ThreadManagementService)({}),
    Layer.mock(ProjectStore.ProjectStoreV2)({}),
    Layer.mock(TerminalManager.TerminalManager)({}),
    Layer.mock(ProjectSetupScriptRunner.ProjectSetupScriptRunner)({}),
    SecureRandom.layerWebCrypto,
  );
};

const start = Effect.fn("start")(function* (owner: "node" | "ortresd") {
  const asked = yield* Queue.unbounded<string>();
  const { environment } = yield* OrtresdInternalTestkit.serveFake(
    {},
    {
      "internal.orchestration.instances": () => Effect.succeed(null),
      "internal.orchestration.begin": () => Effect.succeed(null),
      "internal.orchestration.committed": () => Stream.never,
      "internal.orchestration.call": ({ method }) => Effect.as(Queue.offer(asked, method), null),
    },
  );
  const followed: Array<string> = [];
  const recovery = OrtresdThreads.layerProviderRuntimeRecovery.pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(EventSink.EventSinkV2)({}),
        Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
          listInstances: Effect.succeed([]),
          listUnavailable: Effect.succeed([]),
          subscribeChanges: subscribeNothing,
        }),
        Layer.mock(ProviderRegistry.ProviderRegistry)({
          getProviders: Effect.succeed([]),
          streamChanges: Stream.never,
        }),
      ),
    ),
  );
  const services = yield* Layer.build(
    Layer.merge(recovery, ThreadReactors.layer).pipe(
      Layer.provide(hostServices(followed)),
      Layer.provide(RuntimeLayer.layerEventInfrastructure),
      Layer.provide(
        Layer.mergeAll(
          SqlitePersistence.layerMemory,
          ServerConfig.layerTest(process.cwd(), { prefix: "thread-reactors-" }),
        ),
      ),
      Layer.provide(NodeServices.layer),
      Layer.provide(
        Layer.mergeAll(
          Layer.succeed(ThreadsOwner, owner),
          // The reactors of this server subscribe before they wait for it.
          Layer.succeed(ServerActivation, owner === "node" ? Effect.never : Effect.void),
          ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment })),
        ),
      ),
    ),
  );
  yield* Context.get(services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
    .recover;
  return { asked, followed };
});

const subscribeNothing = Effect.flatMap(PubSub.unbounded<void>(), PubSub.subscribe);

it.live("starts no reactor in this server when ortresd runs the threads", () =>
  Effect.gen(function* () {
    const { asked, followed } = yield* start("ortresd");
    assert.strictEqual(yield* Queue.take(asked), "reactors.start");
    assert.deepStrictEqual(followed, []);
  }).pipe(Effect.scoped),
);

it.live("starts every reactor in this server when it runs the threads", () =>
  Effect.gen(function* () {
    const { asked, followed } = yield* start("node");
    // Settlement, idle compaction, pull request sync, its watch twice, questions and limits.
    assert.deepStrictEqual(followed.toSorted(), ["branches", ...Array(7).fill("events")]);
    assert.strictEqual(yield* Queue.size(asked), 0);
  }).pipe(Effect.scoped),
);
