import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as Scheduler from "../scheduling/Scheduler.ts";
import * as DelegatedTaskQuestionReactor from "./DelegatedTaskQuestionReactor.ts";
import * as IdleCompactionService from "./IdleCompactionService.ts";
import * as ProjectionStore from "./ProjectionStore.ts";
import * as PullRequestSyncReactor from "./PullRequestSyncReactor.ts";
import * as PullRequestWatchReactor from "./PullRequestWatchReactor.ts";
import * as RuntimeLayer from "./runtimeLayer.ts";
import * as ThreadSettlementService from "./ThreadSettlementService.ts";
import { layerByOwner } from "./ThreadsOwner.ts";
import * as UsageLimitRecoveryWorker from "./UsageLimitRecoveryWorker.ts";
import * as WorktreeBranchSync from "./WorktreeBranchSync.ts";

const layerSettlement = Layer.effectDiscard(
  ThreadSettlementService.make.pipe(Effect.flatMap((service) => service.start())),
);

const layerIdleCompaction = Layer.effectDiscard(
  IdleCompactionService.make.pipe(Effect.flatMap((service) => service.start())),
);

const layerPullRequestSync = Layer.effectDiscard(
  Effect.gen(function* () {
    const service = yield* PullRequestSyncReactor.PullRequestSyncReactor;
    yield* service.start();
  }),
).pipe(Layer.provideMerge(PullRequestSyncReactor.layer));

const layerPullRequestWatch = Layer.effectDiscard(
  Effect.gen(function* () {
    const service = yield* PullRequestWatchReactor.PullRequestWatchReactor;
    yield* service.start();
  }),
).pipe(Layer.provide(PullRequestWatchReactor.layer));

const layerDelegatedTaskQuestions = Layer.effectDiscard(
  Effect.gen(function* () {
    const service = yield* DelegatedTaskQuestionReactor.DelegatedTaskQuestionReactor;
    yield* service.start();
  }),
).pipe(Layer.provide(DelegatedTaskQuestionReactor.layer));

/**
 * What acts on threads without a request, all of it in the process that runs the threads. Two of
 * any one would settle, compact, wake or resume the same thread. ThreadPullRequestService is not
 * among them: it always runs here, on this server's lookups of a checkout's pull request.
 */
export const layer = layerByOwner(
  Layer.mergeAll(
    layerSettlement,
    layerIdleCompaction,
    layerPullRequestSync,
    layerPullRequestWatch,
    layerDelegatedTaskQuestions,
    WorktreeBranchSync.layer,
    UsageLimitRecoveryWorker.layer,
  ).pipe(Layer.provide(ProjectionStore.layer), Layer.provide(Scheduler.layer)),
  RuntimeLayer.layerOrtresdThreadReactors,
);
