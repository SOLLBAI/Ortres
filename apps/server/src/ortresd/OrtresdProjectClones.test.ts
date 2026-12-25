import { assert, it } from "@effect/vitest";
import { ProjectId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as ProjectEnrichmentService from "../project/ProjectEnrichmentService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as RepositoryIdentityResolver from "../project/RepositoryIdentityResolver.ts";
import * as VcsStatusBroadcaster from "../vcs/VcsStatusBroadcaster.ts";
import * as OrtresdProjectClones from "./OrtresdProjectClones.ts";

const clone = { projectId: "p1", title: "Repo", workspaceRoot: "/work/repo" };
const cloned = { projectId: "p1", workspaceRoot: "/work/repo" };

const harness = (options: { readonly conflict?: boolean; readonly updateFails?: boolean }) => {
  const calls: Array<string> = [];
  const record = (call: string) =>
    Effect.sync(() => {
      calls.push(call);
    });
  const services = Layer.mergeAll(
    Layer.mock(ProjectService.ProjectService)({
      create: (input) =>
        options.conflict
          ? Effect.fail(
              new ProjectService.ProjectConflictError({
                projectId: input.projectId,
                workspaceRoot: input.workspaceRoot,
                conflictingProjectId: ProjectId.make("p0"),
              }),
            )
          : record(`create ${input.commandId}`).pipe(Effect.as({} as never)),
      update: (input) =>
        options.updateFails
          ? Effect.die("the write failed")
          : record(`update ${input.commandId}`).pipe(Effect.as({} as never)),
    }),
    Layer.mock(RepositoryIdentityResolver.RepositoryIdentityResolver)({
      resolve: (cwd) => record(`identity ${cwd}`).pipe(Effect.as(null)),
    }),
    Layer.mock(ProjectEnrichmentService.ProjectEnrichmentService)({
      invalidate: () => record("invalidate"),
      request: () => record("enrich"),
    }),
    Layer.mock(VcsStatusBroadcaster.VcsStatusBroadcaster)({
      refreshStatus: () => Effect.die("no status in this test"),
    }),
  );
  const layer = OrtresdProjectClones.layerRegister.pipe(
    Layer.provideMerge(OrtresdProjectClones.layer),
    Layer.provide(services),
  );
  return { calls, layer };
};

it.effect("creates the project under the clone's command id", () => {
  const { calls, layer } = harness({});
  return Effect.gen(function* () {
    const handlers = yield* OrtresdProjectClones.makeHandlers;
    assert.deepStrictEqual(yield* handlers.projectCloneCreate(clone), { status: "created" });
    assert.deepStrictEqual(calls, ["create project-clone-create:p1"]);
  }).pipe(Effect.provide(layer));
});

it.effect("answers the project that already owns the destination", () => {
  const { layer } = harness({ conflict: true });
  return Effect.gen(function* () {
    const handlers = yield* OrtresdProjectClones.makeHandlers;
    assert.deepStrictEqual(yield* handlers.projectCloneCreate(clone), {
      status: "conflict",
      conflictingProjectId: ProjectId.make("p0"),
    });
  }).pipe(Effect.provide(layer));
});

it.effect("records a finished clone and refreshes its enrichment", () => {
  const { calls, layer } = harness({});
  return Effect.gen(function* () {
    const handlers = yield* OrtresdProjectClones.makeHandlers;
    yield* handlers.projectCloneDone(cloned);
    assert.deepStrictEqual(calls, [
      "identity /work/repo",
      "update project-clone-done:p1",
      "invalidate",
      "enrich",
    ]);
  }).pipe(Effect.provide(layer));
});

it.effect("dies when the project cannot record the clone", () => {
  const { layer } = harness({ updateFails: true });
  return Effect.gen(function* () {
    const handlers = yield* OrtresdProjectClones.makeHandlers;
    const exit = yield* Effect.exit(handlers.projectCloneDone(cloned));
    assert.isTrue(Exit.hasDies(exit));
  }).pipe(Effect.provide(layer));
});

it.effect("dies before the runtime has registered", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdProjectClones.makeHandlers;
    const exit = yield* Effect.exit(handlers.projectCloneCreate(clone));
    assert.isTrue(Exit.hasDies(exit));
  }).pipe(Effect.provide(OrtresdProjectClones.layer)),
);
