import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";

const deferral = { _tag: "OrtresdDefer" };

/** A fake ortresd from before it could run ACP agents. */
export const acpRegistryUnknown = {
  "internal.acpRegistry.connect": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.dispatchContinuation": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.events": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.resolved": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.continuationDispatched": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.clearContinuation": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.continuationRunEndedWithoutStarting": () =>
    Effect.die("Unknown request tag"),
  "internal.acpRegistry.releaseContinuation": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.setMcpSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.clearMcpSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.recordHtmlRender": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.takeHtmlRender": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.toolResultEpoch": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.recordToolResult": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.acceptUrlAuthentication": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.openSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.closeSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.readSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.hasPendingBackgroundWork": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.ensureThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.resumeThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.startTurn": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.compactThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.steerTurn": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.awaitBackgroundTasks": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.interruptTurn": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.respondToRuntimeRequest": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.readThreadSnapshot": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.rollbackThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.forkThread": () => Effect.die("Unknown request tag"),
};

/** The writes of a fake ortresd that leaves the task and team tables to this server. */
export const tableDeferrals = {
  ...acpRegistryUnknown,
  "internal.host.environment": () => Effect.succeed(null),
  "internal.orchestration.cleanupAttachments": () => Effect.die(deferral),
  "internal.orchestration.scheduleEffectWork": () => Stream.die(deferral),
  "internal.orchestration.finishEffectAttempt": () => Effect.succeed(null),
  "internal.orchestration.wakeEffectWork": () => Effect.succeed(null),
  "internal.orchestration.planThreadCreate": () => Effect.die(deferral),
  "internal.orchestration.replayThread": () => Effect.succeed(null),
  "internal.orchestration.streamThread": () => Stream.die(deferral),
  "internal.orchestration.threadCommits": () => Effect.succeed(null),
  "internal.tasks.streamChanges": () => Stream.die(deferral),
  "internal.tasks.create": () => Effect.die(deferral),
  "internal.tasks.update": () => Effect.die(deferral),
  "internal.tasks.setStatus": () => Effect.die(deferral),
  "internal.tasks.claim": () => Effect.die(deferral),
  "internal.tasks.confirm": () => Effect.die(deferral),
  "internal.tasks.assign": () => Effect.die(deferral),
  "internal.tasks.addUpdate": () => Effect.die(deferral),
  "internal.tasks.delete": () => Effect.die(deferral),
  "internal.teamWorkspace.save": () => Effect.die(deferral),
  "internal.teamWorkspace.claimRequest": () => Effect.die(deferral),
  "internal.teamWorkspace.releaseRequest": () => Effect.die(deferral),
  "internal.teamWorkspace.moveTeam": () => Effect.die(deferral),
};

/** The rest of a fake ortresd that only a test of other methods connects to. */
export const vcsDeferrals = {
  "internal.ping": () => Effect.succeed("pong" as const),
  "internal.ticks": () => Stream.die(deferral),
  "internal.vcs.streamBranchStatus": () => Stream.die(deferral),
  "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
  "internal.vcs.streamBranchChanges": () => Stream.die(deferral),
  "internal.vcs.readLocalStatus": () => Effect.die(deferral),
  "internal.vcs.readRemoteDetails": () => Effect.die(deferral),
  "internal.vcs.readRemoteStatus": () => Effect.die(deferral),
  "internal.vcs.streamStatus": () => Stream.die(deferral),
  "internal.vcs.getStatus": () => Effect.die(deferral),
  "internal.vcs.refreshStatus": () => Effect.die(deferral),
  "internal.vcs.refreshLocalStatus": () => Effect.die(deferral),
  "internal.vcs.refreshPullRequestStatus": () => Effect.die(deferral),
  "internal.vcs.refreshAfterCheckout": () => Effect.die(deferral),
  "internal.lifecycle.publish": () => Effect.succeed(null),
  "internal.vcs.nodeRequests": () => Stream.never,
  "internal.vcs.answer": () => Effect.succeed(null),
};
