import { assert, describe, it } from "@effect/vitest";
import { ProjectId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as CloudManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as OrtresdDispatch from "./OrtresdDispatch.ts";

const request = {
  op: "projectCreate",
  input: { commandId: "c", projectId: "p", title: "T", workspaceRoot: "/a" },
};

const services = Layer.mergeAll(
  Layer.mock(ProjectService.ProjectService)({
    create: (input) =>
      Effect.fail(
        new ProjectService.ProjectConflictError({
          projectId: input.projectId,
          workspaceRoot: input.workspaceRoot,
          conflictingProjectId: ProjectId.make("other"),
        }),
      ),
  }),
  Layer.mock(ThreadManagementService.ThreadManagementService)({}),
  Layer.mock(ScheduledTaskService.ScheduledTaskService)({}),
  Layer.mock(Orchestrator.OrchestratorV2)({}),
  Layer.mock(CloudManagedEndpointRuntime.CloudManagedEndpointRuntime)({
    inspectConnector: Effect.succeed(null),
  }),
);

describe("OrtresdDispatch", () => {
  it.effect("dies until a dispatcher is registered, then answers a refusal as a value", () =>
    Effect.gen(function* () {
      const handlers = yield* OrtresdDispatch.makeHandlers;
      const early = yield* Effect.exit(handlers.orchestrationDispatch({ op: "ready" }));
      assert.isTrue(Exit.isFailure(early));

      const registry = yield* OrtresdDispatch.OrtresdDispatch;
      yield* registry.register(yield* OrtresdDispatch.make);
      assert.deepEqual(yield* handlers.orchestrationDispatch({ op: "ready" }), { ok: null });

      assert.deepEqual(yield* handlers.orchestrationDispatch({ op: "connectHostname" }), {
        ok: null,
      });

      const refused = yield* handlers.orchestrationDispatch(request);
      assert.isTrue("error" in refused);
      if ("error" in refused) {
        assert.equal(refused.error.conflictingProjectId, "other");
        assert.equal(refused.error.message, "Workspace /a already belongs to project other.");
      }
    }).pipe(Effect.provide(Layer.merge(OrtresdDispatch.layer, services))),
  );
});
