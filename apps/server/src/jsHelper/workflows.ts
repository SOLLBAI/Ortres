// `ortres-js-helper.mjs workflows`: loads the definition files and runs their code for an ortresd
// without Node (rust/crates/ortresd/src/without_node/work_workflows.rs), over JSON lines.
import * as NodeReadline from "node:readline";

import * as NodePath from "@effect/platform-node/NodePath";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FiberSet from "effect/FiberSet";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as OrtresdWorkflowBodies from "../ortresd/OrtresdWorkflowBodies.ts";
import { wireInput } from "../ortresd/wireInput.ts";
import { noteReference } from "../workflows/runReferences.ts";
import { AgentTurn, WorkflowAgentError, WorkflowAgents } from "../workflows/WorkflowAgents.ts";
import { WorkflowForge, WorkflowForgeError } from "../workflows/WorkflowForge.ts";
import type { ReferenceInput } from "../workflows/WorkflowStore.ts";

type Answer = { readonly value: unknown } | { readonly error: string };
type FromOrtresd =
  | { readonly id: number; readonly tag: string; readonly payload: unknown }
  | ({ readonly answer: number } & Answer);

/** Definitions may print, so standard output is only the protocol's after this. */
const takeOutput = () => {
  const write = process.stdout.write.bind(process.stdout);
  process.stdout.write = process.stderr.write.bind(process.stderr);
  return (message: object) => void write(`${JSON.stringify(message)}\n`);
};

const decodeTurn = Schema.decodeUnknownEffect(AgentTurn);

const serve = Effect.gen(function* () {
  const send = takeOutput();
  const waiting = new Map<number, (answer: Answer) => void>();
  let asked = 0;
  const call = (tag: string, payload: unknown): Effect.Effect<unknown, string> =>
    Effect.callback<unknown, string>((resume) => {
      const id = ++asked;
      waiting.set(id, (answer) =>
        resume("error" in answer ? Effect.fail(answer.error) : Effect.succeed(answer.value)),
      );
      send({ id, tag, payload: wireInput(payload) });
      return Effect.sync(() => void waiting.delete(id));
    });

  const forge = Effect.fnUntraced(function* (method: string, input: object) {
    const answer = (yield* call("forge", { method, input }).pipe(
      Effect.mapError((reason) => new WorkflowForgeError({ reason })),
    )) as {
      readonly value: never;
      readonly error?: string;
      readonly references: ReadonlyArray<ReferenceInput>;
    };
    yield* Effect.forEach(answer.references, noteReference, { discard: true });
    if (answer.error !== undefined) return yield* new WorkflowForgeError({ reason: answer.error });
    return answer.value;
  });
  // ortresd reads and stops the turns itself; a body only starts them.
  const ortresdOnly = () => Effect.die("Only ortresd asks this of an agent");
  const services = Layer.mergeAll(
    NodePath.layer,
    Layer.succeed(
      WorkflowAgents,
      WorkflowAgents.of({
        start: Effect.fn("WorkflowAgents.start")(function* (input) {
          const turn = yield* call("agentStart", input).pipe(
            Effect.mapError((reason) => new WorkflowAgentError({ reason })),
          );
          return yield* Effect.orDie(decodeTurn(turn));
        }),
        result: ortresdOnly,
        interrupt: ortresdOnly,
      }),
    ),
    Layer.succeed(
      WorkflowForge,
      WorkflowForge.of({
        issues: {
          list: (query) => forge("issuesList", query),
          read: (issue) => forge("issuesRead", issue),
          comment: (issue, body) => forge("issuesComment", { issue, body }),
          setState: (issue, state) => forge("issuesSetState", { issue, state }),
          create: (input) => forge("issuesCreate", input),
        },
        pullRequests: {
          list: (query) => forge("pullRequestsList", query),
          read: (pullRequest) => forge("pullRequestsRead", pullRequest),
          comment: (pullRequest, body) => forge("pullRequestsComment", { pullRequest, body }),
          act: (pullRequest, action, options) =>
            forge("pullRequestsAct", { pullRequest, action, mergeMethod: options?.mergeMethod }),
        },
      }),
    ),
  );
  const { handlers } = yield* OrtresdWorkflowBodies.make({
    "internal.workflows.store": (input) => call("store", input),
    "internal.workflows.journal": (input) => call("journal", input),
    "internal.workflows.jobDone": (input) => call("jobDone", input),
  }).pipe(Effect.provide(services));

  const answer = Effect.fnUntraced(function* (id: number, tag: string, payload: unknown) {
    const handler = Object.hasOwn(handlers, tag)
      ? handlers[tag as keyof typeof handlers]
      : () => Effect.die(`Unknown request of ortresd: ${tag}`);
    const exit = yield* Effect.exit(handler(payload) as Effect.Effect<unknown>);
    send(
      Exit.isSuccess(exit)
        ? { answer: id, value: exit.value }
        : { answer: id, error: Cause.pretty(exit.cause) },
    );
  });
  const run = yield* FiberSet.makeRuntime<never, void, never>();
  const lines = NodeReadline.createInterface({ input: process.stdin });
  lines.on("line", (line) => {
    const message = JSON.parse(line) as FromOrtresd;
    if ("tag" in message) {
      run(answer(message.id, message.tag, message.payload));
      return;
    }
    waiting.get(message.answer)?.(message);
    waiting.delete(message.answer);
  });
  // A definition's own timers must not outlive ortresd.
  lines.on("close", () => process.exit(0));
  return yield* Effect.never;
});

export const runWorkflows = (): Promise<never> => Effect.runPromise(Effect.scoped(serve));
