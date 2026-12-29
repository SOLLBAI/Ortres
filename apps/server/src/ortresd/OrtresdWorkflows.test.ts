import { EnvironmentId } from "@ortres/contracts";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as SqlClient from "effect/sql/SqlClient";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ThreadManagement from "../orchestration-v2/ThreadManagementService.ts";
import * as ThreadLaunch from "../orchestration-v2/ThreadLaunchService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as PeerLinks from "../peer/PeerLinks.ts";
import * as PeerMcpClient from "../peer/PeerMcpClient.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as ThreadIssueService from "../orchestration-v2/ThreadIssueService.ts";
import * as ServerSettings from "../serverSettings.ts";
import { WorkflowForge } from "../workflows/WorkflowForge.ts";
import * as WorkflowRuntime from "../workflows/WorkflowRuntime.ts";
import * as Workflows from "../workflows/Workflows.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdWorkflows from "./OrtresdWorkflows.ts";

type Fields = Readonly<Record<string, any>>;

const run = Effect.fn("run")(function* (
  owns: boolean,
  use: (
    workflows: Workflows.Workflows["Service"],
    calls: Array<string>,
  ) => Effect.Effect<void, Workflows.WorkflowError>,
  answer: (method: string, args: Fields) => Fields = () => ({ value: null }),
) {
  const calls: Array<string> = [];
  const local = Layer.effectContext(
    Effect.sync(() => {
      calls.push("built here");
      return Context.make(Workflows.Workflows, {
        cancel: (runId: string) => Effect.sync(() => void calls.push(`cancel here ${runId}`)),
      } as unknown as Workflows.Workflows["Service"]).pipe(
        Context.add(WorkflowRuntime.WorkflowDefinitions, {} as never),
      );
    }),
  );
  const ortresd = Layer.mock(OrtresdInternal.OrtresdThreadCalls)({
    "internal.workflows.activate": () =>
      owns ? Effect.succeed(null) : Effect.die({ _tag: "OrtresdDefer" }),
    "internal.workflows.turn": () => Effect.succeed(null),
    "internal.workflows.call": ({ method, args }: Fields) =>
      Effect.sync(() => {
        calls.push(`${method} ${JSON.stringify(args)}`);
        return answer(method, args);
      }),
    "internal.workflows.run": () =>
      Stream.make({ status: "running" }, { status: "waiting" }, { status: "completed" }),
  } as never);
  yield* Effect.gen(function* () {
    yield* use(yield* Workflows.Workflows, calls);
  }).pipe(
    Effect.provide(
      OrtresdWorkflows.layerOver(local).pipe(
        Layer.provide(
          Layer.mergeAll(
            ortresd,
            Layer.mock(WorkflowForge)({} as never),
            Layer.mock(PeerMcpClient.PeerMcpClient)({}),
            Layer.mock(PeerLinks.PeerLinks)({}),
            Layer.mock(ServerEnvironment.ServerEnvironment)({
              getEnvironmentId: Effect.succeed(EnvironmentId.make("environment-test")),
            }),
            Layer.mock(SqlClient.SqlClient)({} as never),
            Layer.mock(ThreadManagement.ThreadManagementService)({}),
            Layer.mock(ThreadLaunch.ThreadLaunchService)({}),
            Layer.mock(ProjectService.ProjectService)({}),
            Layer.mock(ProviderRegistry.ProviderRegistry)({}),
            Layer.mock(ThreadIssueService.ThreadIssueService)({}),
            ServerSettings.layerTest(),
          ),
        ),
        Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortres-workflows-" })),
        Layer.provideMerge(Layer.mergeAll(NodeCrypto.layer, NodeServices.layer)),
        Layer.orDie,
      ),
    ),
  );
  return calls;
});

it.effect("asks ortresd for every call once it serves workflows", () =>
  Effect.gen(function* () {
    const calls = yield* run(
      true,
      (workflows) =>
        Effect.gen(function* () {
          yield* workflows.cancel("one", "enough");
          yield* workflows.signal({ runId: "one", wait: "go" }, 1, { id: "s", ttl: "1 minute" });
          const done = yield* workflows.waitFor("one", (current) => current.status === "completed");
          assert.equal(done.status, "completed");
          assert.isTrue(
            Option.isNone(
              yield* workflows.deliver({ hookId: "h", token: "t", request: {} as never }),
            ),
          );
        }),
      (method) => ({ value: method === "signal" ? "delivered" : null }),
    );
    assert.deepEqual(calls, [
      'cancel {"runId":"one","reason":"enough"}',
      'signal {"address":{"runId":"one","wait":"go"},"value":1,"options":{"id":"s","ttl":60000}}',
      'deliver {"hookId":"h","token":"t","request":{}}',
    ]);
  }),
);

it.effect("fails as the workflow there did", () =>
  run(
    true,
    (workflows) =>
      Effect.gen(function* () {
        const missing = yield* Effect.flip(workflows.get("gone"));
        assert.instanceOf(missing, Workflows.WorkflowRunNotFoundError);
        const unknown = yield* Effect.flip(workflows.start("x", {}, { idempotencyKey: "k" }));
        assert.instanceOf(unknown, Workflows.WorkflowNotRegisteredError);
      }).pipe(Effect.orDie),
    (method) => ({
      error:
        method === "get"
          ? { _tag: "WorkflowRunNotFoundError", runId: "gone" }
          : { _tag: "WorkflowNotRegisteredError", workflow: "x" },
    }),
  ),
);

it.effect("runs workflows here when ortresd defers", () =>
  Effect.gen(function* () {
    const calls = yield* run(false, (workflows) => workflows.cancel("one"));
    assert.deepEqual(calls, ["built here", "cancel here one"]);
  }),
);
