// @effect-diagnostics anyUnknownInErrorContext:off -- A workflow's code fails with errors of its own.
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as RpcClientError from "effect/rpc/RpcClientError";
import { type Activity, DurableDeferred, Workflow, WorkflowEngine } from "effect/workflow";

import { checkOutput, rejectionText } from "../orchestration-v2/runOutput.ts";
import { loadDefinitions } from "../workflows/definitionModule.ts";
import { StepReferences } from "../workflows/runReferences.ts";
import { EngineLink, forStep, KeyValues } from "../workflows/stepServices.ts";
import {
  END_STEP,
  engineTag,
  type EngineWorkflow,
  engineWorkflow,
  layerDefinition,
  text,
  type WorkflowDefinition,
} from "../workflows/workflow.ts";
import { AgentTurn, WorkflowAgents } from "../workflows/WorkflowAgents.ts";
import {
  type IssueQuery,
  type PullRequestAddress,
  type PullRequestQuery,
  WorkflowForge,
} from "../workflows/WorkflowForge.ts";
import * as Workflows from "../workflows/Workflows.ts";
import * as WorkflowStore from "../workflows/WorkflowStore.ts";
import { wireInput } from "./wireInput.ts";

/**
 * A workflow's code runs in Node. With the threads in ortresd its runs are kept there: ortresd
 * has this process load the definition files, starts each pass over a body and each step's code as a job here, and what the
 * code asks of the engine, the store and other runs is asked of ortresd.
 */

/** What a body asks of ortresd. */
export interface OrtresdCalls {
  readonly "internal.workflows.store": (input: {
    readonly method: string;
    readonly args: unknown;
  }) => Effect.Effect<unknown, unknown>;
  readonly "internal.workflows.journal": (input: {
    readonly pass: string;
    readonly method: string;
    readonly args: unknown;
  }) => Effect.Effect<unknown, unknown>;
  readonly "internal.workflows.jobDone": (input: {
    readonly id: string;
    readonly answer: unknown;
  }) => Effect.Effect<unknown, unknown>;
}

const isUnanswered = Schema.is(RpcClientError.RpcClientError);
const ASK_AGAIN = Duration.millis(500);
/** Jobs done whose ids are remembered, for a request that is made again after a lost answer. */
const JOBS_REMEMBERED = 1000;
/** How long a step's code is kept for ortresd to start it once its pass is over. */
const STEP_KEPT = Duration.minutes(5);

type Fields = Readonly<Record<string, unknown>>;

const JobInput = Schema.Struct({
  id: Schema.String,
  kind: Schema.Literals(["body", "activity", "onEnd", "agentResult", "agentInterrupt", "forge"]),
  payload: Schema.Unknown,
});
const decodeJob = Schema.decodeUnknownEffect(JobInput);
const decodeId = Schema.decodeUnknownEffect(Schema.Struct({ id: Schema.String }));

const decodeLoad = Schema.decodeUnknownEffect(
  Schema.Struct({ module: Schema.String, load: Schema.Number }),
);
const decodeCheck = Schema.decodeUnknownEffect(
  Schema.Struct({ schema: Schema.Record(Schema.String, Schema.Json), json: Schema.String }),
);

/** One of the errors of `Workflows`, from its fields. */
export const workflowError = (error: unknown): Workflows.WorkflowError => {
  const fields = error as Fields;
  switch (fields._tag) {
    case "WorkflowNotRegisteredError":
      return new Workflows.WorkflowNotRegisteredError({
        workflow: String(fields.workflow),
        ...(typeof fields.version === "number" ? { version: fields.version } : {}),
      });
    case "WorkflowRunNotFoundError":
      return new Workflows.WorkflowRunNotFoundError({ runId: String(fields.runId) });
    case "WorkflowHookBusyError":
      return new Workflows.WorkflowHookBusyError({ hook: String(fields.hook) });
    default:
      return new Workflows.WorkflowInputError({ problem: String(fields.problem) });
  }
};

const millisOf = (input: Duration.Input) =>
  Math.min(Duration.toMillis(Duration.fromInputUnsafe(input)), Number.MAX_SAFE_INTEGER);

/** What ortresd keeps of a definition. The rest is its code. */
const describe = (id: string, definition: WorkflowDefinition) =>
  wireInput({
    id,
    name: definition.name,
    version: definition.version,
    resumeAfterMs: definition.resumeAfter.map((rest) => millisOf(rest)),
    triggers: definition.triggers.map((trigger) =>
      trigger.kind === "webhook" ? { kind: trigger.kind, name: trigger.name } : { ...trigger },
    ),
    asks: definition.asks,
    hasOnEnd: definition.onEnd !== undefined,
  });

/** The options of a signal as ortresd reads them. */
export const signalOptions = (options: { readonly id: string; readonly ttl?: Duration.Input }) => ({
  id: options.id,
  ...(options.ttl === undefined ? {} : { ttl: millisOf(options.ttl) }),
});

type AskStore = (method: string, args: Fields) => Effect.Effect<unknown>;

/** The store of runs, of which a body only uses these. */
const storeOver = Effect.fn("OrtresdWorkflowBodies.storeOver")(function* (ask: AskStore) {
  const changes = yield* PubSub.unbounded<string>();
  const told = (method: string, args: Fields) => Effect.asVoid(ask(method, args));
  const asked = <A>(method: string, args: Fields) => ask(method, args) as Effect.Effect<A>;
  const maybe = <A>(method: string, args: Fields) =>
    Effect.map(asked<A | null>(method, args), (value) => value ?? undefined);
  const store: Partial<WorkflowStore.WorkflowStore["Service"]> = {
    changes,
    runStarted: (run) => told("runStarted", { ...run }),
    runStatus: (runId, status, detail) => told("runStatus", { runId, status, detail }),
    runResumed: (runId) => told("runResumed", { runId }),
    runPaused: (runId, detail, held) => told("runPaused", { runId, detail, held }),
    runEnded: (runId, status, detail, value) => asked("runEnded", { runId, status, detail, value }),
    runTitle: (runId, title) => told("runTitle", { runId, title }),
    runTags: (runId, tags) => told("runTags", { runId, tags }),
    stepStarted: (runId, name, kind) => asked("stepStarted", { runId, name, kind }),
    stepEnded: (runId, name, status, detail) => told("stepEnded", { runId, name, status, detail }),
    stepResult: (runId, name, value, said) => told("stepResult", { runId, name, value, said }),
    stepDetail: (runId, name, detail) => told("stepDetail", { runId, name, detail }),
    stepThread: (runId, name, threadId, environment, turnId) =>
      told("stepThread", { runId, name, threadId, environment, turnId }),
    waitOpened: (wait) => told("waitOpened", { ...wait }),
    waitClosed: (runId, name) => told("waitClosed", { runId, name }),
    waitReopened: (runId, name, token) => told("waitReopened", { runId, name, token }),
    waitAt: (address) => maybe("waitAt", { address }),
    mark: (runId, name) => asked("mark", { runId, name }),
    mailNext: (addresses, passed) =>
      maybe("mailNext", { addresses, passed: passed === undefined ? undefined : [...passed] }),
    mailDelete: (signalId) => told("mailDelete", { signalId }),
    mailDeliver: (signalId, runId, name, woke) =>
      asked("mailDeliver", { signalId, runId, name, woke }),
    referenceNoted: (runId, step, reference) => told("referenceNoted", { runId, step, reference }),
  };
  return store as WorkflowStore.WorkflowStore["Service"];
});

interface Overlay {
  /** What each key held when it was first read. */
  readonly reads: Map<string, string | undefined>;
  readonly writes: Map<string, string | undefined>;
  readonly parent: Overlay | undefined;
}
const Transaction = Context.Reference<Overlay | undefined>(
  "ortres/ortresd/OrtresdWorkflowBodies/Transaction",
  { defaultValue: () => undefined },
);

/**
 * A transaction holds back its writes and hands them over at its end. ortresd refuses them when
 * a key it read has changed since, and it then runs again. Transactions here take turns, so only
 * a person changing a key by hand can cause that.
 */
const keyValuesOver = Effect.fn("OrtresdWorkflowBodies.keyValuesOver")(function* (ask: AskStore) {
  const turn = yield* Semaphore.make(1);
  const kept = (key: string) =>
    Effect.map(ask("keyGet", { key }), (value) => (value as string | null) ?? undefined);
  const read = (overlay: Overlay | undefined, key: string): Effect.Effect<string | undefined> => {
    if (overlay === undefined) return kept(key);
    if (overlay.writes.has(key)) return Effect.succeed(overlay.writes.get(key));
    if (overlay.parent !== undefined) return read(overlay.parent, key);
    if (overlay.reads.has(key)) return Effect.succeed(overlay.reads.get(key));
    return Effect.tap(kept(key), (value) => Effect.sync(() => overlay.reads.set(key, value)));
  };
  const pairs = (entries: ReadonlyMap<string, string | undefined>) =>
    [...entries].map(([key, valueJson]) => ({ key, valueJson }));
  const commit = (overlay: Overlay) =>
    ask("keyCommit", { reads: pairs(overlay.reads), writes: pairs(overlay.writes) });
  const write = (key: string, valueJson: string | undefined) =>
    Effect.flatMap(Transaction, (overlay) =>
      overlay === undefined
        ? turn.withPermits(1)(
            Effect.asVoid(ask("keyCommit", { reads: [], writes: [{ key, valueJson }] })),
          )
        : Effect.sync(() => {
            overlay.writes.set(key, valueJson);
          }),
    );
  return KeyValues.of({
    get: Effect.fn("KeyValues.get")((key) =>
      Effect.flatMap(Transaction, (overlay) => read(overlay, key)),
    ),
    set: write,
    delete: Effect.fn("KeyValues.delete")((key) => write(key, undefined)),
    list: Effect.fnUntraced(function* (prefix) {
      const listed = (yield* ask("keyList", { prefix })) as ReadonlyArray<{
        readonly key: string;
        readonly valueJson: string;
      }>;
      const innermost = yield* Transaction;
      if (innermost === undefined) return listed;
      const all = new Map<string, string | undefined>(
        listed.map((row) => [row.key, row.valueJson] as const),
      );
      const overlays: Array<Overlay> = [];
      for (let at: Overlay | undefined = innermost; at !== undefined; at = at.parent) {
        overlays.unshift(at);
      }
      for (const [key, value] of all) {
        if (!overlays[0]!.reads.has(key)) overlays[0]!.reads.set(key, value);
      }
      for (const overlay of overlays) {
        for (const [key, value] of overlay.writes) {
          if (key.startsWith(prefix)) all.set(key, value);
        }
      }
      return [...all]
        .flatMap(([key, valueJson]) => (valueJson === undefined ? [] : [{ key, valueJson }]))
        .toSorted((left, right) => (left.key < right.key ? -1 : 1));
    }),
    transaction: Effect.fnUntraced(function* (effect) {
      const parent = yield* Transaction;
      const open = (): Overlay => ({ reads: new Map(), writes: new Map(), parent });
      if (parent !== undefined) {
        const overlay = open();
        const value = yield* Effect.provideService(effect, Transaction, overlay);
        for (const [key, valueJson] of overlay.writes) parent.writes.set(key, valueJson);
        return value;
      }
      return yield* turn.withPermits(1)(
        Effect.gen(function* () {
          while (true) {
            const overlay = open();
            const value = yield* Effect.provideService(effect, Transaction, overlay);
            if (overlay.writes.size === 0 || (yield* commit(overlay)) === true) return value;
          }
        }),
      );
    }),
  });
});

interface Step {
  readonly activity: Activity.Any;
  readonly context: Context.Context<never>;
}
interface Registered {
  readonly definition: WorkflowDefinition;
  readonly workflow: EngineWorkflow;
  readonly execute: (
    payload: object,
    executionId: string,
  ) => Effect.Effect<
    unknown,
    unknown,
    WorkflowEngine.WorkflowInstance | WorkflowEngine.WorkflowEngine
  >;
}

/** The pass a body is run in, by the instance it is given. */
const Pass = Context.Reference<string>("ortres/ortresd/OrtresdWorkflowBodies/Pass", {
  defaultValue: () => "",
});

const suspended = { suspended: true } as const;
const hostOnly = () => Effect.die("Only ortresd does this to a workflow run");

/** The collected references of the forge and agent calls ortresd makes for itself. */
const collecting = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.suspend(() => {
    const references: Array<WorkflowStore.ReferenceInput> = [];
    return effect.pipe(
      Effect.provideService(StepReferences, {
        note: (reference) => Effect.sync(() => void references.push(reference)),
      }),
      Effect.exit,
      Effect.map((exit) => ({ ...answerOf(exit), references })),
    );
  });

const answerOf = (exit: Exit.Exit<unknown, unknown>) =>
  Exit.isSuccess(exit)
    ? { value: exit.value ?? null }
    : { error: text(Cause.squash(exit.cause)) || "The step broke." };

export const make = Effect.fn("OrtresdWorkflowBodies.make")(function* (ortresd: OrtresdCalls) {
  const path = yield* Path.Path;
  const agents = yield* WorkflowAgents;
  const forge = yield* WorkflowForge;
  const scope = yield* Scope.Scope;

  /** For what may be heard twice. A lost connection to ortresd is asked over the next one. */
  const patiently = <A, E>(ask: Effect.Effect<A, E>): Effect.Effect<A> =>
    Effect.gen(function* () {
      while (true) {
        const exit = yield* Effect.exit(ask);
        if (Exit.isSuccess(exit)) return exit.value;
        if (Cause.hasInterruptsOnly(exit.cause)) return yield* Effect.interrupt;
        const lost = Option.exists(Cause.findErrorOption(exit.cause), isUnanswered);
        if (!lost) return yield* Effect.die(Cause.squash(exit.cause));
        yield* Effect.sleep(ASK_AGAIN);
      }
    });

  const answered = Effect.fnUntraced(function* (answer: unknown) {
    const fields = answer as Fields;
    if ("defect" in fields) return yield* Effect.die(new Error(String(fields.defect)));
    return fields;
  });
  const ask: AskStore = (method, args) =>
    ortresd["internal.workflows.store"]({ method, args: wireInput(args) }).pipe(
      Effect.orDie,
      Effect.flatMap(answered),
      Effect.map((fields) => fields.value),
    );
  const askLink = <A, E extends Workflows.WorkflowError = Workflows.WorkflowError>(
    method: string,
    args: Fields,
  ): Effect.Effect<A, E> =>
    ortresd["internal.workflows.store"]({ method: `link.${method}`, args: wireInput(args) }).pipe(
      Effect.orDie,
      Effect.flatMap(answered),
      Effect.flatMap((fields) =>
        "error" in fields
          ? Effect.fail(workflowError(fields.error) as E)
          : Effect.succeed(fields.value as A),
      ),
    );

  const byId = new Map<string, Registered>();
  /** The one loaded last of each version of a workflow. */
  const byTag = new Map<string, Registered>();
  const steps = new Map<string, Step>();
  const clocks = new Map<string, number>();
  const journal = (method: string, args: Fields) =>
    Effect.flatMap(Pass, (pass) =>
      patiently(ortresd["internal.workflows.journal"]({ pass, method, args: wireInput(args) })),
    ) as Effect.Effect<{ readonly value?: unknown; readonly suspended?: true }>;

  const encodeFor = (registered: Registered, input: unknown) =>
    Schema.encodeUnknownEffect(Schema.toCodecJson(registered.definition.payload))(input);

  const link = EngineLink.of({
    current: {
      signal: (address, value, options) =>
        askLink<"delivered" | "buffered", Workflows.WorkflowInputError>("signal", {
          address,
          value,
          options: signalOptions(options),
        }),
      signalAll: (address, value) => Effect.orDie(askLink("signalAll", { address, value })),
      start: Effect.fnUntraced(function* (workflow, input, options) {
        const registered = [...byTag.values()]
          .filter(({ definition }) =>
            options.version === undefined
              ? definition.name === workflow
              : definition.name === workflow && definition.version === options.version,
          )
          .toSorted((left, right) => right.definition.version - left.definition.version)[0];
        // ortresd says which workflow is not registered.
        if (registered === undefined) {
          return yield* askLink<{ readonly runId: string }>("start", { workflow, options });
        }
        const encoded = yield* Effect.result(encodeFor(registered, input));
        return yield* askLink<{ readonly runId: string }>("start", {
          workflow,
          options,
          ...(Result.isSuccess(encoded)
            ? { input: encoded.success }
            : {
                refused: `The payload does not fit workflow ${workflow}: ${text(encoded.failure)}`,
              }),
        });
      }),
      cancel: (runId, reason) => Effect.asVoid(askLink("cancel", { runId, reason })),
      list: (filter) => Effect.orDie(askLink("list", { ...filter })),
      ended: (runId) => Effect.asVoid(Effect.orDie(askLink("ended", { runId }))),
      watchTurn: (runId, wait) =>
        Effect.asVoid(Effect.orDie(askLink("watchTurn", { runId, wait }))),
    },
    // ortresd counts the steps under way itself.
    inFlight: { track: (_, effect) => effect, busy: () => false, settled: () => Effect.void },
  });

  const executes = new Map<string, Registered["execute"]>();
  const engine = WorkflowEngine.makeUnsafe({
    register: (workflow, execute) => Effect.sync(() => void executes.set(workflow._tag, execute)),
    execute: hostOnly,
    poll: hostOnly,
    interrupt: hostOnly,
    interruptUnsafe: hostOnly,
    resume: hostOnly,
    activityExecute: Effect.fnUntraced(function* (activity) {
      const pass = yield* Pass;
      const key = `${pass}/${activity.name}`;
      steps.set(key, { activity, context: yield* Effect.context<never>() });
      const answer = yield* journal("activity", { name: activity.name });
      if ("value" in answer) {
        steps.delete(key);
        return new Workflow.Complete({ exit: Exit.succeed(answer.value) });
      }
      // ortresd may still be about to start it: another step ended the pass.
      yield* Effect.sleep(STEP_KEPT).pipe(
        Effect.andThen(Effect.sync(() => steps.delete(key))),
        Effect.forkIn(scope),
      );
      return new Workflow.Suspended({});
    }),
    deferredResult: Effect.fnUntraced(function* (deferred) {
      const { executionId } = yield* WorkflowEngine.WorkflowInstance;
      const ms = clocks.get(`${executionId}/${deferred.name}`);
      const answer = yield* ms === undefined
        ? journal("deferred", { name: deferred.name })
        : journal("clock", { name: deferred.name, ms });
      if (!("value" in answer)) return Option.none();
      clocks.delete(`${executionId}/${deferred.name}`);
      return Option.some(Exit.succeed(ms === undefined ? answer.value : undefined));
    }),
    deferredDone: Effect.fnUntraced(function* ({ workflowName, executionId, deferredName, exit }) {
      if (!Exit.isSuccess(exit)) return yield* hostOnly();
      const token = new DurableDeferred.TokenParsed({ workflowName, executionId, deferredName })
        .asToken;
      yield* journal("succeed", { token, value: exit.value });
    }),
    scheduleClock: (_, { executionId, clock }) =>
      Effect.sync(
        () => void clocks.set(`${executionId}/${clock.deferred.name}`, millisOf(clock.duration)),
      ),
  });

  const store = yield* storeOver(ask);
  const keyValues = yield* keyValuesOver(ask);
  const services = Context.make(WorkflowStore.WorkflowStore, store).pipe(
    Context.add(KeyValues, keyValues),
    Context.add(EngineLink, link),
    Context.add(WorkflowForge, forge),
    Context.add(WorkflowAgents, agents),
    Context.add(WorkflowEngine.WorkflowEngine, engine),
  );

  const register = Effect.fn("OrtresdWorkflowBodies.register")(function* (
    id: string,
    definition: WorkflowDefinition,
  ) {
    const workflow = engineWorkflow(definition);
    yield* Layer.build(layerDefinition(definition, workflow)).pipe(
      Effect.provideContext(services),
      Scope.provide(scope),
    );
    const execute = executes.get(workflow._tag)!;
    const registered = { definition, workflow, execute };
    byId.set(id, registered);
    byTag.set(engineTag(definition), registered);
  });

  /** An id is the same in every process that loads the file as the same `load`. */
  const load = Effect.fn("OrtresdWorkflowBodies.load")(function* (input: unknown) {
    const { module, load: count } = yield* Effect.orDie(decodeLoad(input));
    const loaded = yield* Effect.result(
      loadDefinitions(module, count).pipe(Effect.provideService(Path.Path, path)),
    );
    if (Result.isFailure(loaded)) {
      const { cause } = loaded.failure;
      return {
        error: { cause: text(cause), stack: cause instanceof Error ? (cause.stack ?? "") : "" },
      };
    }
    const described: Array<unknown> = [];
    for (const [index, definition] of loaded.success.entries()) {
      const id = `definition-${count}-${index + 1}`;
      yield* register(id, definition);
      described.push(describe(id, definition));
    }
    return { definitions: described };
  });

  const check = Effect.fn("OrtresdWorkflowBodies.check")(function* (input: unknown) {
    const { schema, json } = yield* Effect.orDie(decodeCheck(input));
    const checked = yield* checkOutput(schema, json);
    return Result.isSuccess(checked) ? { value: null } : { error: rejectionText(checked.failure) };
  });

  const registeredAs = (id: unknown) => {
    const registered = byId.get(String(id));
    return registered === undefined
      ? Effect.die("A workflow's code is not loaded")
      : Effect.succeed(registered);
  };

  /** A pass that nothing in the body can carry on ends as `suspended`. */
  const body = Effect.fnUntraced(function* (payload: Fields) {
    const { execute, workflow } = yield* registeredAs(payload.definition);
    const instance = WorkflowEngine.WorkflowInstance.initial(workflow, String(payload.runId));
    const ended = yield* Workflow.intoResult(
      execute(payload.payload as object, String(payload.runId)),
    ).pipe(
      Effect.provideService(WorkflowEngine.WorkflowInstance, instance),
      Effect.provideContext(services),
      Effect.provideService(Pass, String(payload.pass)),
      Effect.onInterrupt(() =>
        Effect.sync(() => {
          instance.suspended = true;
          instance.abandoned = true;
        }),
      ),
    );
    if (ended._tag === "Complete") return answerOf(ended.exit);
    return instance.cause === undefined ? suspended : { error: text(Cause.squash(instance.cause)) };
  });

  const activity = Effect.fnUntraced(function* (payload: Fields) {
    const key = `${String(payload.pass)}/${String(payload.name)}`;
    const step = steps.get(key);
    if (step === undefined) return { error: "The step's code is no longer loaded." };
    const { executionId, workflow } = Context.get(
      step.context as Context.Context<WorkflowEngine.WorkflowInstance>,
      WorkflowEngine.WorkflowInstance,
    );
    const execute = step.activity.executeEncoded as Effect.Effect<unknown, unknown>;
    const exit = yield* execute.pipe(
      Effect.provideService(
        WorkflowEngine.WorkflowInstance,
        WorkflowEngine.WorkflowInstance.initial(workflow, executionId),
      ),
      Effect.scoped,
      Effect.provideContext(step.context),
      Effect.exit,
    );
    return answerOf(exit);
  });

  /** The cleanup of a cancelled run, whose body is gone. */
  const onEnd = Effect.fnUntraced(function* (payload: Fields) {
    const { definition } = yield* registeredAs(payload.definition);
    const end = payload.end as {
      readonly id: string;
      readonly outcome: "cancelled";
      readonly reason: string | null;
    };
    const ended = Schema.decodeUnknownEffect(Schema.toCodecJson(definition.payload))(
      payload.input,
    ).pipe(
      Effect.flatMap(
        (input) =>
          definition.onEnd?.(input as never, { ...end, reason: end.reason ?? undefined }) ??
          Effect.void,
      ),
      Effect.as(null),
      Effect.provideContext(forStep(store, keyValues, link, forge, end.id, END_STEP)),
    );
    return answerOf(yield* Effect.exit(ended));
  });

  const run = (kind: typeof JobInput.Type.kind, input: unknown): Effect.Effect<unknown> => {
    const payload = input as Fields;
    switch (kind) {
      case "body":
        return body(payload);
      case "activity":
        return activity(payload);
      case "onEnd":
        return onEnd(payload);
      case "agentResult":
        return collecting(
          Effect.flatMap(Schema.decodeUnknownEffect(AgentTurn)(payload.turn), (turn) =>
            agents.result(turn, {
              quiet:
                typeof payload.quietMs === "number" ? Duration.millis(payload.quietMs) : undefined,
            }),
          ),
        );
      case "agentInterrupt":
        return Effect.map(
          Effect.exit(
            agents.interrupt({
              threadId: String(payload.threadId),
              environment: (payload.environment as string | null) ?? undefined,
              turnId: (payload.turnId as string | null) ?? undefined,
            }),
          ),
          answerOf,
        );
      case "forge": {
        switch (payload.method) {
          case "issuesList":
            return collecting(forge.issues.list(payload.input as IssueQuery));
          case "pullRequestsList":
            return collecting(forge.pullRequests.list(payload.input as PullRequestQuery));
          case "pullRequestsRead":
            return collecting(forge.pullRequests.read(payload.input as PullRequestAddress));
          default:
            return Effect.die(`Unknown forge call of ortresd: ${String(payload.method)}`);
        }
      }
    }
  };

  const running = new Map<string, Fiber.Fiber<unknown>>();
  const taken = new Set<string>();
  const start = Effect.fn("OrtresdWorkflowBodies.start")(function* (input: unknown) {
    const { id, kind, payload } = yield* Effect.orDie(decodeJob(input));
    if (taken.has(id)) return null;
    taken.add(id);
    const fiber = yield* run(kind, payload).pipe(
      Effect.exit,
      Effect.flatMap((exit) =>
        patiently(
          ortresd["internal.workflows.jobDone"]({
            id,
            answer: Exit.isSuccess(exit) ? exit.value : answerOf(exit),
          }),
        ),
      ),
      Effect.ensuring(
        Effect.sync(() => {
          running.delete(id);
          if (taken.size > JOBS_REMEMBERED + running.size) {
            const [oldest] = [...taken].filter((known) => !running.has(known));
            if (oldest !== undefined) taken.delete(oldest);
          }
        }),
      ),
      Effect.forkIn(scope),
    );
    running.set(id, fiber);
    return null;
  });
  const stop = Effect.fn("OrtresdWorkflowBodies.stop")(function* (input: unknown) {
    const { id } = yield* Effect.orDie(decodeId(input));
    const fiber = running.get(id);
    if (fiber !== undefined) yield* Effect.forkIn(Fiber.interrupt(fiber), scope);
    return null;
  });

  /** The payload as a run keeps it. */
  const encode = Effect.fn("OrtresdWorkflowBodies.encode")(function* (input: unknown) {
    const { definition, input: value } = input as Fields;
    const registered = yield* registeredAs(definition);
    return answerOf(yield* Effect.exit(encodeFor(registered, value)));
  });

  const hookKey = Effect.fn("OrtresdWorkflowBodies.hookKey")(function* (input: unknown) {
    const { definition, hook, request } = input as Fields;
    const registered = yield* registeredAs(definition);
    const trigger = registered.definition.triggers.find(
      (candidate) => candidate.kind === "webhook" && candidate.name === hook,
    );
    return answerOf(
      yield* Effect.exit(
        Effect.try({
          try: () => (trigger?.kind === "webhook" ? trigger.key?.(request as never) : undefined),
          catch: (error) => new Workflows.WorkflowInputError({ problem: text(error) }),
        }),
      ),
    );
  });

  return {
    register,
    /** The definitions that are loaded under `ids`. */
    definitions: (ids: ReadonlyArray<string>) =>
      ids.flatMap((id) => byId.get(id)?.definition ?? []),
    handlers: {
      workflowLoad: load,
      workflowEncode: encode,
      workflowHookKey: hookKey,
      workflowCheckOutput: check,
      workflowJob: start,
      workflowJobStop: stop,
    },
  };
});
