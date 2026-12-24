import * as Effect from "effect/Effect";
import * as Stream from "effect/Stream";

const deferral = { _tag: "OrtresdDefer" };

/** The writes of a fake ortresd that leaves the task and team tables to this server. */
export const tableDeferrals = {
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
