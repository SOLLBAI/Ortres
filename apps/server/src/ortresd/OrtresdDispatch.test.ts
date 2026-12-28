import { assert, describe, it } from "@effect/vitest";
import { ProjectId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import fixture from "../../../../rust/fixtures/scheduled_dispatch.json" with { type: "json" };

import * as CloudManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as ProjectSetupScriptRunner from "../project/ProjectSetupScriptRunner.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as OrtresdDispatch from "./OrtresdDispatch.ts";

const request = {
  op: "projectCreate",
  input: { commandId: "c", projectId: "p", title: "T", workspaceRoot: "/a" },
};

const dispatched: Array<object> = [];
const setupRuns: Array<ProjectSetupScriptRunner.ProjectSetupScriptRunnerInput> = [];

const services = Layer.mergeAll(
  Layer.mock(ProjectSetupScriptRunner.ProjectSetupScriptRunner)({
    runForThread: (input) =>
      Effect.sync(() => {
        setupRuns.push(input);
        return { status: "no-script" } as const;
      }),
  }),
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
  Layer.mock(ThreadManagementService.ThreadManagementService)({
    dispatch: (command) =>
      Effect.sync(() => {
        dispatched.push(command);
        return { sequence: 7, storedEvents: [] };
      }),
  }),
  Layer.mock(ScheduledTaskService.ScheduledTaskService)({}),
  Layer.mock(Orchestrator.OrchestratorV2)({}),
  Layer.mock(CloudManagedEndpointRuntime.CloudManagedEndpointRuntime)({
    inspectConnector: Effect.succeed(null),
  }),
  Layer.mock(ThreadLaunchService.ThreadLaunchService)({}),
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

      const setup = { threadId: "thread", projectCwd: "/a", worktreePath: "/b" };
      assert.deepEqual(
        yield* handlers.orchestrationDispatch({ op: "projectSetupScript", input: setup }),
        { ok: null },
      );
      assert.deepEqual(setupRuns as ReadonlyArray<object>, [setup]);
      assert.deepEqual(yield* handlers.orchestrationDispatch({ op: "connectHostname" }), {
        ok: null,
      });

      const card = {
        type: "link_request.record",
        commandId: "command:link",
        threadId: "thread",
        runId: "run",
        nodeId: "node",
        turnItemId: "item",
        reason: "To run the tests there",
        linkStatus: "declined",
      };
      assert.deepEqual(
        yield* handlers.orchestrationDispatch({ op: "linkRequestRecord", input: card }),
        { ok: { sequence: 7 } },
      );
      assert.deepEqual(dispatched, [card]);

      const refused = yield* handlers.orchestrationDispatch(request);
      assert.isTrue("error" in refused);
      if ("error" in refused) {
        assert.equal(refused.error.conflictingProjectId, "other");
        assert.equal(refused.error.message, "Workspace /a already belongs to project other.");
      }
    }).pipe(Effect.provide(Layer.merge(OrtresdDispatch.layer, services))),
  );
});

const strict = { onExcessProperty: "error" } as const;
const decodeLaunch = Schema.decodeUnknownSync(OrtresdDispatch.ScheduledLaunch);
const decodeSend = Schema.decodeUnknownSync(OrtresdDispatch.ScheduledSend);

/** The payloads `ortresd`'s scheduler sends, which host_tests.rs asserts it sends. */
it("decodes the launch and the send ortresd sends for a due task", () => {
  const launch = decodeLaunch(fixture.launch, strict);
  const send = decodeSend(fixture.send, strict);
  assert.equal(launch.initialMessage.scheduledTaskId, "scheduled-task:one");
  assert.equal(send.threadId, "t");
});
