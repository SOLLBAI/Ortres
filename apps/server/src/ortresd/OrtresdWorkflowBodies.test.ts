import { assert, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import { store } from "../workflows/stepServices.ts";
import { webhook } from "../workflows/triggers.ts";
import { sleep, step, workflow, type WorkflowDefinition } from "../workflows/workflow.ts";
import { WorkflowAgentError, WorkflowAgents } from "../workflows/WorkflowAgents.ts";
import { WorkflowForge } from "../workflows/WorkflowForge.ts";
import * as OrtresdWorkflowBodies from "./OrtresdWorkflowBodies.ts";

type Fields = Readonly<Record<string, any>>;

/** What ortresd keeps of one run, answering as its engine does. */
const setup = Effect.fn("setup")(function* (definition: WorkflowDefinition) {
  const kept = new Map<string, unknown>();
  const values = new Map<string, string>();
  const asked: Array<string> = [];
  const waiting = new Map<string, Deferred.Deferred<Fields>>();
  const answers: Record<string, (args: Fields) => Fields> = {
    stepStarted: () => ({ value: 1 }),
    runEnded: () => ({ value: true }),
    mark: () => ({ value: 1 }),
    keyGet: ({ key }) => ({ value: values.get(key) ?? null }),
    keyList: ({ prefix }) => ({
      value: [...values]
        .filter(([key]) => key.startsWith(prefix))
        .map(([key, valueJson]) => ({ key, valueJson })),
    }),
    keyCommit: ({ reads, writes }) => {
      if (reads.some((read: Fields) => values.get(read.key) !== read.valueJson)) {
        return { value: false };
      }
      for (const { key, valueJson } of writes) {
        if (valueJson === undefined) values.delete(key);
        else values.set(key, valueJson);
      }
      return { value: true };
    },
  };
  let jobs = 0;
  let bodies: Effect.Success<ReturnType<typeof OrtresdWorkflowBodies.make>>;
  const job = Effect.fnUntraced(function* (kind: string, payload: Fields, id = `job-${++jobs}`) {
    const done = yield* Deferred.make<Fields>();
    waiting.set(id, done);
    yield* bodies.handlers.workflowJob({ id, kind, payload });
    return yield* Deferred.await(done);
  });
  const calls = {
    "internal.workflows.store": ({ method, args }: Fields) =>
      Effect.sync(() => {
        asked.push(method);
        return answers[method]?.(args) ?? { value: null };
      }),
    "internal.workflows.journal": ({ pass, method, args }: Fields) =>
      Effect.gen(function* () {
        if (method === "succeed") {
          kept.set("woken", args.value);
          return { value: null };
        }
        const key = `${method}/${args.name}`;
        if (method === "clock") asked.push(`clock ${args.ms}`);
        if (kept.has(key)) return { value: kept.get(key) };
        if (method !== "activity") return { suspended: true };
        const answer = yield* job("activity", { pass, name: args.name });
        if ("error" in answer) {
          kept.set("failed", answer.error);
          return { suspended: true };
        }
        kept.set(key, answer.value);
        return { value: answer.value };
      }),
    "internal.workflows.jobDone": ({ id, answer }: Fields) =>
      Effect.gen(function* () {
        yield* Deferred.succeed(waiting.get(id)!, answer as Fields);
        return null;
      }),
  } as OrtresdWorkflowBodies.OrtresdCalls;
  const layer = Layer.mergeAll(
    Path.layer,
    Layer.mock(WorkflowAgents)({
      result: () => Effect.fail(new WorkflowAgentError({ reason: "The agent left." })),
    }),
    Layer.mock(WorkflowForge)({} as never),
  );
  bodies = yield* OrtresdWorkflowBodies.make(calls).pipe(Effect.provide(layer));
  yield* bodies.register("one", definition);
  let passes = 0;
  return {
    kept,
    values,
    asked,
    answers,
    bodies,
    job,
    pass: (input: unknown = {}) =>
      job("body", {
        pass: `pass-${++passes}`,
        definition: "one",
        runId: "run-1",
        payload: { idempotencyKey: "k", input },
      }),
  };
});

it.effect("a body goes over its finished steps without running them again", () =>
  Effect.gen(function* () {
    const ran: Array<string> = [];
    const counted = (name: string) =>
      step(
        name,
        { returns: Schema.String },
        Effect.sync(() => {
          ran.push(name);
          return name;
        }),
      );
    const run = yield* setup(
      workflow("steps", { version: 1, payload: Schema.Struct({}), returns: Schema.String }, () =>
        Effect.gen(function* () {
          const [left, right] = yield* Effect.all([counted("left"), counted("right")], {
            concurrency: 2,
          });
          yield* sleep("rest", "2 hours");
          return `${left} ${right} ${yield* counted("last")}`;
        }),
      ) as never,
    );
    assert.deepEqual(yield* run.pass(), { suspended: true });
    assert.deepEqual(ran.toSorted(), ["left", "right"]);
    assert.include(run.asked, "clock 7200000");

    run.kept.set("clock/DurableClock/sleep/rest", null);
    assert.deepEqual(yield* run.pass(), {
      value: { outcome: "completed", value: "left right last" },
    });
    assert.deepEqual(ran.toSorted(), ["last", "left", "right"]);
  }).pipe(Effect.scoped),
);

it.effect("a step that fails stops the pass, and says why", () =>
  Effect.gen(function* () {
    const run = yield* setup(
      workflow("breaks", { version: 1, payload: Schema.Struct({}) }, () =>
        step("bad", { returns: Schema.Void, retry: { times: 0 } }, Effect.fail("it broke")),
      ) as never,
    );
    assert.deepEqual(yield* run.pass(), { suspended: true });
    assert.include(String(run.kept.get("failed")), "it broke");
    assert.include(run.asked, "runPaused");
  }).pipe(Effect.scoped),
);

it.effect("a body that breaks outside a step pauses its run", () =>
  Effect.gen(function* () {
    const run = yield* setup(
      workflow("defect", { version: 1, payload: Schema.Struct({}) }, () =>
        Effect.die(new Error("outside")),
      ) as never,
    );
    assert.deepEqual(yield* run.pass(), { error: "outside" });
    assert.include(run.asked, "runPaused");
  }).pipe(Effect.scoped),
);

it.effect("a store transaction that lost a race runs again over the new value", () =>
  Effect.gen(function* () {
    let tries = 0;
    let race = () => {};
    const count = store.entry("count", Schema.Number);
    const run = yield* setup(
      workflow("counts", { version: 1, payload: Schema.Struct({}), returns: Schema.Number }, () =>
        step(
          "add",
          { returns: Schema.Number },
          store.transaction(
            Effect.gen(function* () {
              tries += 1;
              const held = Option.getOrElse(yield* count.get, () => 0);
              if (tries === 1) race();
              yield* count.set(held + 1);
              return yield* Effect.map(count.get, Option.getOrThrow);
            }),
          ),
        ),
      ) as never,
    );
    // Someone sets the key while the step computes.
    race = () => void run.values.set("count", "5");
    assert.deepEqual(yield* run.pass(), { value: { outcome: "completed", value: 6 } });
    assert.equal(tries, 2);
    assert.equal(run.values.get("count"), "6");
  }).pipe(Effect.scoped),
);

it.effect("a job given twice runs once, and one nobody waits for stops", () =>
  Effect.gen(function* () {
    let entered = 0;
    let stopped = false;
    const inside = yield* Deferred.make<void>();
    const left = yield* Deferred.make<void>();
    const run = yield* setup(
      workflow("holds", { version: 1, payload: Schema.Struct({}) }, () =>
        Effect.suspend(() => {
          entered += 1;
          return Deferred.succeed(inside, undefined);
        }).pipe(
          Effect.andThen(Effect.never),
          Effect.onInterrupt(() => {
            stopped = true;
            return Deferred.succeed(left, undefined);
          }),
        ),
      ) as never,
    );
    const payload = {
      pass: "p",
      definition: "one",
      runId: "run-1",
      payload: { idempotencyKey: "k", input: {} },
    };
    yield* Effect.forkScoped(run.job("body", payload, "same"));
    yield* Deferred.await(inside);
    yield* run.bodies.handlers.workflowJob({ id: "same", kind: "body", payload });
    yield* run.bodies.handlers.workflowJobStop({ id: "same" });
    yield* Deferred.await(left);
    assert.equal(entered, 1);
    assert.isTrue(stopped);
    assert.notInclude(run.asked, "runPaused");
  }).pipe(Effect.scoped),
);

it.effect("answers what only a definition's code knows", () =>
  Effect.gen(function* () {
    const ended: Array<unknown> = [];
    const run = yield* setup(
      workflow(
        "knows",
        {
          version: 1,
          payload: Schema.Struct({ at: Schema.DateTimeUtc }),
          triggers: [
            webhook("hook", { key: (request) => String(request.headers["x-id"]) }),
          ] as never,
          onEnd: (payload, end) =>
            Effect.sync(() => ended.push([typeof payload.at, end.outcome, end.reason])),
        },
        () => Effect.void,
      ) as never,
    );
    const bad = yield* run.bodies.handlers.workflowEncode({
      definition: "one",
      input: { at: "soon" },
    });
    assert.property(bad, "error");
    assert.deepEqual(
      yield* run.bodies.handlers.workflowHookKey({
        definition: "one",
        hook: "hook",
        request: { headers: { "x-id": "7" }, body: null, query: {} },
      }),
      { value: "7" },
    );
    assert.deepEqual(
      yield* run.job("onEnd", {
        definition: "one",
        input: { at: "2026-01-01T00:00:00.000Z" },
        end: { id: "run-1", outcome: "cancelled", reason: null },
      }),
      { value: null },
    );
    assert.deepEqual(ended, [["object", "cancelled", undefined]]);
    assert.deepEqual(
      yield* run.job("agentResult", {
        turn: { threadId: "t", turnId: "u" },
        quietMs: null,
      }),
      { error: "The agent left.", references: [] },
    );
  }).pipe(Effect.scoped),
);
