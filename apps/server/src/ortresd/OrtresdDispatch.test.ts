import { assert, describe, it } from "@effect/vitest";
import { ProjectId, ProviderInstanceId, ThreadId } from "@ortres/contracts";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import fixture from "../../../../rust/fixtures/scheduled_dispatch.json" with { type: "json" };

import * as CloudManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import {
  type PullRequestTestThread,
  v2PullRequestThread,
} from "../orchestration-v2/testkit/pullRequestFixtures.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as ProjectSetupScriptRunner from "../project/ProjectSetupScriptRunner.ts";
import * as RepositoryIdentityResolver from "../project/RepositoryIdentityResolver.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as OrtresdDispatch from "./OrtresdDispatch.ts";

const request = {
  op: "projectCreate",
  input: { commandId: "c", projectId: "p", title: "T", workspaceRoot: "/a" },
};

const dispatched: Array<object> = [];
const setupRuns: Array<ProjectSetupScriptRunner.ProjectSetupScriptRunnerInput> = [];

const refreshed: Array<unknown> = [];
const project = {
  id: ProjectId.make("project"),
  title: "Project",
  workspaceRoot: "/a",
  defaultModelSelection: null,
  scripts: [],
  createdAt: "2026-08-01T00:00:00.000Z",
  updatedAt: "2026-08-01T00:00:00.000Z",
};

const thread: PullRequestTestThread = {
  id: ThreadId.make("thread"),
  projectId: project.id,
  title: "Thread",
  modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5" },
  runtimeMode: "full-access",
  interactionMode: "default",
  branch: null,
  worktreePath: null,
  pullRequests: [],
  createdAt: "2026-08-01T00:00:00.000Z",
  updatedAt: "2026-08-20T00:00:00.000Z",
  archivedAt: null,
  settledOverride: null,
  settledAt: null,
  latestUserMessageAt: "2026-08-20T00:00:00.000Z",
};

const services = Layer.mergeAll(
  SecureRandom.layerWebCrypto,
  Layer.mock(ProjectStore.ProjectStoreV2)({ listShells: () => Effect.succeed([project]) }),
  Layer.mock(RepositoryIdentityResolver.RepositoryIdentityResolver)({
    resolve: () => Effect.succeed(null),
  }),
  Layer.mock(PullRequestService.PullRequestService)({
    refreshAfterTurn: (projectId, options) =>
      Effect.sync(() => {
        refreshed.push([projectId, options]);
      }),
  }),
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
    getShell: () => Effect.succeedSome(project),
  }),
  Layer.mock(ThreadManagementService.ThreadManagementService)({
    dispatch: (command) =>
      Effect.sync(() => {
        dispatched.push(command);
        return { sequence: 7, storedEvents: [] };
      }),
  }),
  Layer.mock(ScheduledTaskService.ScheduledTaskService)({}),
  Layer.mock(Orchestrator.OrchestratorV2)({
    getThreadShell: () => Effect.succeed(v2PullRequestThread(thread)),
    dispatch: (command) =>
      Effect.sync(() => {
        dispatched.push(command);
        return { sequence: 8, storedEvents: [] };
      }),
  }),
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

describe("stackedActionFinished", () => {
  const skipped = { status: "skipped_not_requested" };
  const pushed = {
    action: "push",
    branch: skipped,
    commit: skipped,
    push: { status: "pushed", branch: "topic", upstreamBranch: "origin/topic", setUpstream: true },
    pr: skipped,
    toast: { title: "Pushed to origin/topic", cta: { kind: "none" } },
  };
  const opened = {
    ...pushed,
    action: "create_pr",
    push: skipped,
    pr: { status: "created", number: 12, url: "https://github.com/acme/app/pull/12" },
  };
  const finish = Effect.fn(function* (input: object) {
    dispatched.length = 0;
    refreshed.length = 0;
    const dispatcher = yield* OrtresdDispatch.OrtresdDispatch;
    yield* dispatcher.register(yield* OrtresdDispatch.make);
    const handlers = yield* OrtresdDispatch.makeHandlers;
    return yield* handlers.orchestrationDispatch({ op: "stackedActionFinished", input });
  });

  it.effect("refreshes the pull requests of a pushed branch", () =>
    Effect.gen(function* () {
      assert.deepEqual(yield* finish({ cwd: "/a", result: pushed }), { ok: null });
      assert.deepEqual(refreshed, [["project", { pushed: true }]]);
      assert.deepEqual(dispatched, []);
    }).pipe(Effect.provide(Layer.merge(OrtresdDispatch.layer, services))),
  );

  it.effect("links the pull request to the thread that asked for it", () =>
    Effect.gen(function* () {
      yield* finish({ cwd: "/a", threadId: "thread", result: opened });
      assert.deepEqual(refreshed, []);
      assert.equal(dispatched.length, 1);
      const [{ commandId, ...link }] = dispatched as [{ commandId: string }];
      assert.match(commandId, /^server:pr-created-link:/);
      assert.deepEqual(link as object, {
        type: "thread.pull-request.link",
        threadId: "thread",
        host: "github.com",
        repository: "acme/app",
        number: 12,
        url: "https://github.com/acme/app/pull/12",
        source: "created",
      });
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
