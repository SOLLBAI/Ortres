// The eval's side of the protocol between ortresd and the helper that runs a workflow's code.
// The code is the server's (`OrtresdWorkflowBodies`); what ortresd does around it is played here,
// in memory, each rule after the Rust it names (under rust/crates/ortresd/src/workflows).
// The rows and messages are JSON text, as ortresd keeps and sends them.
// @effect-diagnostics globalJsonInEffect:off
import * as NodePath from "@effect/platform-node/NodePath";
import * as Clock from "effect/Clock";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { DurableDeferred } from "effect/workflow";

import * as Bodies from "../../apps/server/src/jsHelper/workflows/OrtresdWorkflowBodies.ts";
import {
  type AgentResult,
  WorkflowAgents,
} from "../../apps/server/src/jsHelper/workflows/WorkflowAgents.ts";
import type { WorkflowDefinition } from "../../apps/server/src/jsHelper/workflows/workflow.ts";
import {
  unavailable,
  WorkflowForge,
} from "../../apps/server/src/jsHelper/workflows/WorkflowForge.ts";
import * as Workflows from "../../apps/server/src/jsHelper/workflows/Workflows.ts";
import type {
  SignalAddress,
  WorkflowRunStatus,
} from "../../apps/server/src/jsHelper/workflows/WorkflowStore.ts";
import { wireInput } from "../../apps/server/src/jsHelper/workflows/wireInput.ts";

export type AgentTurnInput = Parameters<WorkflowAgents["Service"]["start"]>[0];
export type Agent = (turn: AgentTurnInput) => Partial<AgentResult>;

type Fields = Readonly<Record<string, any>>;

export interface Run {
  readonly runId: string;
  readonly workflow: string;
  readonly version: number;
  readonly idempotencyKey: string;
  readonly input: unknown;
  readonly parent: { readonly runId: string; readonly wait: string } | undefined;
  status: WorkflowRunStatus;
  detail: string | undefined;
  result: unknown;
  ended: boolean;
  /** A step or the body failed, or the body ended: it is not gone over again. */
  over: boolean;
  /** What `workflow_engine/journal.rs` keeps, by `kind/name`. */
  readonly journal: Map<string, unknown>;
  readonly steps: Map<string, { readonly kind: string; status: string; attempts: number }>;
}
interface Wait {
  readonly runId: string;
  readonly name: string;
  readonly workflow: string;
  readonly key?: string;
  token: string;
  readonly schemaJson: string;
  readonly requestJson?: string | null;
  readonly watchJson?: string | null;
  readonly deadline?: string | null;
  woke?: unknown;
}

/** What outlives a restart: ortresd's database. */
export const database = () => ({
  runs: new Map<string, Run>(),
  waits: new Map<string, Wait>(),
  values: new Map<string, string>(),
  marks: new Map<string, number>(),
  mail: new Map<string, { readonly address: Fields; readonly valueJson: string }>(),
  signalled: new Set<string>(),
  /** The first input of every turn, by its key. */
  asked: new Map<string, AgentTurnInput>(),
  turns: [] as Array<AgentTurnInput>,
});

// ortresd and the helper speak JSON.
const wire = (value: unknown): any => JSON.parse(JSON.stringify(wireInput(value ?? null)));
// workflow_engine/calls.rs, `DELIVERY_HEADERS`.
const DELIVERY_HEADERS = [
  "x-github-delivery",
  "x-gitea-delivery",
  "x-gitlab-event-uuid",
  "linear-delivery",
  "webhook-id",
  "idempotency-key",
];
const HOOK_TOKEN = "eval-token";

// Across every grade in the process: a load under an address used before would get that module.
let loads = 0;

/** One lifetime of the server: the file loaded afresh over the same database. */
export const serve = Effect.fnUntraced(function* (
  file: string,
  definitions: ReadonlyArray<WorkflowDefinition>,
  db: ReturnType<typeof database>,
  agent: Agent,
) {
  const scope = yield* Effect.scope;
  const changes = yield* SubscriptionRef.make(0);
  const changed = SubscriptionRef.update(changes, (count) => count + 1);
  const jobs = new Map<string, Deferred.Deferred<Fields>>();
  const passes = new Map<string, Run>();
  const driven = new Set<Run>();
  const happened = new Map<Run, number>();
  const running = new Map<string, Deferred.Deferred<Fields>>();
  let ids = 0;
  let bodies: Effect.Success<ReturnType<typeof Bodies.make>>;
  /** The loaded id of each definition, by `name@version`. */
  const loaded = new Map<string, string>();

  // host/bodies.rs `work` and `finish`.
  const job = Effect.fnUntraced(function* (kind: string, payload: Fields) {
    const id = `job-${++ids}`;
    const done = yield* Deferred.make<Fields>();
    jobs.set(id, done);
    yield* bodies.handlers.workflowJob({ id, kind, payload: wire(payload) });
    return yield* Deferred.await(done);
  });

  // workflow_engine/runs.rs `kick`, `drive` and `pass`: one pass at a time, and again when
  // something happened while a pass that stopped to wait was at it.
  const kick = (run: Run): Effect.Effect<void> =>
    Effect.suspend(() => {
      happened.set(run, (happened.get(run) ?? 0) + 1);
      if (driven.has(run)) return Effect.void;
      driven.add(run);
      return Effect.asVoid(Effect.forkIn(drive(run), scope));
    });
  const drive = Effect.fnUntraced(function* (run: Run) {
    while (!run.over) {
      const seen = happened.get(run);
      const pass = `pass-${++ids}`;
      passes.set(pass, run);
      const answer = yield* job("body", {
        pass,
        definition: loaded.get(`${run.workflow}@${run.version}`),
        runId: run.runId,
        payload: { idempotencyKey: run.idempotencyKey, input: run.input },
      });
      passes.delete(pass);
      if (!("suspended" in answer)) run.over = true;
      else if (happened.get(run) === seen) break;
    }
    driven.delete(run);
  });

  // workflow_engine/calls.rs `wake` and runs.rs `succeed`: a paused run is left alone, and the
  // first value of a deferred stays.
  const succeed = (token: string, value: unknown) => {
    const { executionId, deferredName } = DurableDeferred.TokenParsed.fromString(
      token as DurableDeferred.Token,
    );
    const run = db.runs.get(executionId)!;
    const key = `deferred/${deferredName}`;
    if (!run.journal.has(key)) run.journal.set(key, value);
    return kick(run);
  };
  const claim = (wait: Wait, woke: unknown) => {
    wait.woke = woke;
    return db.runs.get(wait.runId)?.status === "paused" ? Effect.void : succeed(wait.token, woke);
  };
  const waitAt = (address: Fields) =>
    [...db.waits.values()].find(
      (wait) =>
        wait.woke === undefined &&
        ("runId" in address
          ? wait.runId === address.runId && wait.name === address.wait
          : wait.workflow === address.workflow && wait.key === address.channel),
    );

  // calls.rs `signal`.
  const signal = Effect.fnUntraced(function* (address: Fields, value: unknown, id: string) {
    if (db.signalled.has(id)) return "delivered" as const;
    const valueJson = JSON.stringify(value);
    const wait = waitAt(address);
    if (wait === undefined) {
      db.mail.set(id, { address, valueJson });
      return "buffered" as const;
    }
    const checked = (yield* bodies.handlers.workflowCheckOutput({
      schema: JSON.parse(wait.schemaJson),
      json: valueJson,
    })) as Fields;
    if ("error" in checked) {
      return yield* new Workflows.WorkflowInputError({
        problem: `The value does not fit what ${wait.name} waits for. ${checked.error}`,
      });
    }
    db.signalled.add(id);
    yield* claim(wait, { expired: false, value });
    yield* changed;
    return "delivered" as const;
  });

  // mod.rs `Core::start`: one run per workflow and key.
  const start = Effect.fnUntraced(function* (
    workflow: string,
    input: (definition: string) => Effect.Effect<unknown, Workflows.WorkflowError>,
    options: {
      readonly idempotencyKey: string;
      readonly version?: number;
      readonly parent?: Run["parent"];
    },
  ) {
    const found = definitions
      .filter((one) => one.name === workflow)
      .filter((one) => options.version === undefined || one.version === options.version)
      .toSorted((left, right) => right.version - left.version)[0];
    if (found === undefined) {
      return yield* new Workflows.WorkflowNotRegisteredError({ workflow });
    }
    const same = (run: Run) =>
      run.workflow === workflow && run.idempotencyKey === options.idempotencyKey;
    const earlier = [...db.runs.values()].find(same);
    if (earlier !== undefined) return { runId: earlier.runId };
    const run: Run = {
      runId: `run-${db.runs.size + 1}`,
      workflow,
      version: found.version,
      idempotencyKey: options.idempotencyKey,
      input: yield* input(loaded.get(`${workflow}@${found.version}`)!),
      parent: options.parent,
      status: "running",
      detail: undefined,
      result: undefined,
      ended: false,
      over: false,
      journal: new Map(),
      steps: new Map(),
    };
    db.runs.set(run.runId, run);
    yield* kick(run);
    return { runId: run.runId };
  });
  // A payload from outside is encoded by the definition's code (`encode_payload`).
  const encoded = (workflow: string, value: unknown) => (definition: string) =>
    Effect.flatMap(bodies.handlers.workflowEncode({ definition, input: value }), (answer) => {
      const fields = answer as Fields;
      return "error" in fields
        ? Effect.fail(
            new Workflows.WorkflowInputError({
              problem: `The payload does not fit workflow ${workflow}: ${fields.error}`,
            }),
          )
        : Effect.succeed(wire(fields.value));
    });

  // turns.rs `settle_turn`: every turn of a stand-in has ended at once.
  const watch = (wait: Wait) => {
    const { turn } = (JSON.parse(wait.watchJson!) as Fields).agent;
    const result = {
      ending: "completed",
      detail: "",
      reply: "",
      ...agent(db.asked.get(turn.turnId)!),
    };
    return claim(wait, { expired: false, value: { result: wire(result) } });
  };
  /** Wakes at a time, as a sleeping run and a wait with a deadline are. */
  const sleepUntil = Effect.fnUntraced(function* (time: number, wake: Effect.Effect<void>) {
    let left = time - (yield* Clock.currentTimeMillis);
    while (left > 0) {
      // A timer longer than this fires at once.
      yield* Effect.sleep(Math.min(left, 60_000));
      left = time - (yield* Clock.currentTimeMillis);
    }
    yield* wake;
  });
  const at = (time: number, wake: Effect.Effect<void>) =>
    Effect.asVoid(Effect.forkIn(sleepUntil(time, wake), scope));
  const expiring = (wait: Wait) =>
    wait.deadline == null
      ? Effect.void
      : at(
          Date.parse(wait.deadline),
          Effect.suspend(() =>
            db.waits.get(`${wait.runId}/${wait.name}`) === wait && wait.woke === undefined
              ? Effect.andThen(claim(wait, { expired: true, value: null }), changed)
              : Effect.void,
          ),
        );

  // host/store_calls.rs `store`, with the statements of workflow_store.
  const store = Effect.fnUntraced(function* (method: string, args: Fields) {
    const run = db.runs.get(args.runId)!;
    const key = `${args.runId}/${args.name}`;
    const open = run !== undefined && !run.ended && run.status !== "paused";
    switch (method) {
      case "runStatus":
        if (open) Object.assign(run, { status: args.status, detail: args.detail ?? undefined });
        return null;
      case "runResumed": {
        const out = [...run.steps].find(
          ([, step]) => step.status === "running" && step.kind !== "step",
        );
        if (open) Object.assign(run, { status: out ? "waiting" : "running", detail: out?.[0] });
        return null;
      }
      case "runPaused":
        if (open) Object.assign(run, { status: "paused", detail: args.detail });
        return null;
      case "runEnded":
        if (run.ended) return false;
        Object.assign(run, {
          ended: true,
          status: args.status,
          detail: args.detail ?? undefined,
          result: args.value,
        });
        for (const [name, wait] of db.waits) if (wait.runId === run.runId) db.waits.delete(name);
        return true;
      case "stepStarted": {
        const attempts = (run.steps.get(args.name)?.attempts ?? 0) + 1;
        run.steps.set(args.name, { kind: args.kind, status: "running", attempts });
        return attempts;
      }
      case "stepEnded":
        run.steps.get(args.name)!.status = args.status;
        return null;
      case "waitOpened":
        if (!db.waits.has(key)) {
          db.waits.set(key, { ...args } as Wait);
          yield* expiring(db.waits.get(key)!);
        }
        return null;
      case "waitClosed":
        db.waits.delete(key);
        return null;
      case "waitReopened": {
        const wait = db.waits.get(key)!;
        wait.token = args.token;
        delete wait.woke;
        return null;
      }
      case "waitAt":
        return waitAt(args.address) ?? null;
      case "mark": {
        const count = (db.marks.get(key) ?? 0) + 1;
        db.marks.set(key, count);
        return count;
      }
      case "mailNext": {
        const passed = new Set<string>(args.passed);
        for (const address of args.addresses as ReadonlyArray<Fields>) {
          const found = [...db.mail].find(
            ([id, mail]) =>
              !passed.has(id) && JSON.stringify(mail.address) === JSON.stringify(address),
          );
          if (found) return { signalId: found[0], ...found[1] };
        }
        return null;
      }
      case "mailDelete":
        db.mail.delete(args.signalId);
        return null;
      case "mailDeliver": {
        if (!db.mail.has(args.signalId)) return "gone";
        const wait = db.waits.get(key);
        if (wait === undefined || wait.woke !== undefined) return "claimed";
        wait.woke = args.woke;
        db.mail.delete(args.signalId);
        db.signalled.add(args.signalId);
        return "delivered";
      }
      case "keyGet":
        return db.values.get(args.key) ?? null;
      case "keyList":
        return [...db.values]
          .filter(([name]) => name.startsWith(args.prefix))
          .map(([name, valueJson]) => ({ key: name, valueJson }));
      case "keyCommit":
        if (args.reads.some((read: Fields) => db.values.get(read.key) !== read.valueJson)) {
          return false;
        }
        for (const write of args.writes as ReadonlyArray<Fields>) {
          if (write.valueJson === undefined) db.values.delete(write.key);
          else db.values.set(write.key, write.valueJson);
        }
        return true;
      // Kept for people to read; nothing here reads it back. `runStarted` finds its row made.
      case "runStarted":
      case "runTitle":
      case "runTags":
      case "stepResult":
      case "stepDetail":
      case "stepThread":
      case "referenceNoted":
        return null;
      default:
        return yield* Effect.die(new Error(`The eval does not play ${method}.`));
    }
  });

  // host/store_calls.rs `link`. Not played: signalAll, cancel and list.
  const link = Effect.fnUntraced(function* (method: string, args: Fields) {
    switch (method) {
      case "signal":
        return yield* signal(args.address, args.value, args.options.id);
      case "start":
        return yield* start(
          args.workflow,
          () =>
            args.refused === undefined
              ? Effect.succeed(args.input)
              : Effect.fail(new Workflows.WorkflowInputError({ problem: args.refused })),
          args.options,
        );
      case "watchTurn":
        yield* watch(waitAt({ runId: args.runId, wait: args.wait })!);
        return null;
      // calls.rs `ended`: the run that invoked this one hears how it ended.
      case "ended": {
        const run = db.runs.get(args.runId)!;
        if (run.ended && run.parent) {
          yield* Effect.ignore(
            signal(
              run.parent,
              wire({ outcome: run.status, value: run.result ?? null, reason: run.detail }),
              `${run.runId}/ended`,
            ),
          );
        }
        return null;
      }
      default:
        return yield* Effect.die(new Error(`The eval does not play link.${method}.`));
    }
  });

  // host/bodies.rs `journal`, with `Instance` of workflow_engine/runs.rs.
  const journal = Effect.fnUntraced(function* (passId: string, method: string, args: Fields) {
    const run = passes.get(passId);
    if (run === undefined) return { suspended: true };
    if (method === "succeed") {
      yield* succeed(args.token, args.value);
      return { value: null };
    }
    const key = `${method}/${args.name}`;
    if (method === "clock") {
      const wakes =
        (run.journal.get(key) as number | undefined) ?? (yield* Clock.currentTimeMillis) + args.ms;
      run.journal.set(key, wakes);
      if ((yield* Clock.currentTimeMillis) >= wakes) return { value: null };
      yield* at(wakes, kick(run));
      return { suspended: true };
    }
    if (run.journal.has(key)) return { value: run.journal.get(key) };
    if (method !== "activity") return { suspended: true };
    const id = `${run.runId}/${args.name}`;
    let ending = running.get(id);
    if (ending === undefined) {
      ending = yield* Deferred.make<Fields>();
      running.set(id, ending);
      // It goes to its end whether or not the pass still waits for it.
      yield* job("activity", { pass: passId, name: args.name }).pipe(
        Effect.flatMap((answer) => {
          if ("error" in answer) run.over = true;
          else run.journal.set(key, answer.value);
          running.delete(id);
          return Effect.andThen(Deferred.succeed(ending!, answer), kick(run));
        }),
        Effect.forkIn(scope),
      );
    }
    const answer = yield* Deferred.await(ending);
    return "error" in answer ? { suspended: true } : { value: answer.value };
  });

  const calls: Bodies.OrtresdCalls = {
    "internal.workflows.store": ({ method, args }) => {
      const linked = method.startsWith("link.");
      const answer: Effect.Effect<unknown, Workflows.WorkflowError> = linked
        ? link(method.slice(5), wire(args))
        : store(method, wire(args));
      return answer.pipe(
        Effect.map((value) => ({ value: wire(value) })),
        Effect.catch((error) => Effect.succeed({ error: { ...error, _tag: error._tag } })),
        Effect.tap(() => changed),
      );
    },
    "internal.workflows.journal": ({ pass, method, args }) =>
      journal(pass, method, wire(args)).pipe(Effect.map(wire)),
    "internal.workflows.jobDone": ({ id, answer }) =>
      Effect.suspend(() => Deferred.succeed(jobs.get(id)!, wire(answer))),
  };

  // As `jsHelper/workflows.ts` gives them: a body only starts turns.
  const ortresdOnly = () => Effect.die("Only ortresd asks this of an agent");
  bodies = yield* Bodies.make(calls).pipe(
    Effect.provide(
      Layer.mergeAll(
        NodePath.layer,
        Layer.succeed(WorkflowForge, unavailable),
        Layer.succeed(
          WorkflowAgents,
          WorkflowAgents.of({
            start: Effect.fn("gradeWorkflow.agents.start")(function* (input) {
              const asked = wire(input) as AgentTurnInput;
              if (!db.asked.has(asked.key)) {
                db.asked.set(asked.key, asked);
                db.turns.push(asked);
              }
              return yield* Effect.succeed({
                threadId: asked.thread ?? `thread-${asked.key}`,
                turnId: asked.key,
              });
            }),
            result: ortresdOnly,
            interrupt: ortresdOnly,
          }),
        ),
      ),
    ),
  );
  const answer = (yield* bodies.handlers.workflowLoad({ module: file, load: ++loads })) as Fields;
  if ("error" in answer) return yield* Effect.die(new Error(answer.error.cause));
  for (const { id, name, version } of answer.definitions) loaded.set(`${name}@${version}`, id);

  // What the engine finds in its database when it starts.
  for (const run of db.runs.values()) if (!run.ended && run.status !== "paused") yield* kick(run);
  for (const wait of db.waits.values()) {
    if (wait.woke !== undefined) continue;
    yield* expiring(wait);
    if (wait.watchJson != null) yield* watch(wait);
  }

  /** `read`'s answer, looked for now and after every change, or nothing after ten seconds. */
  const seen = <A>(read: () => Option.Option<A>) =>
    SubscriptionRef.changes(changes).pipe(
      Stream.map(read),
      Stream.filter(Option.isSome),
      Stream.runHead,
      Effect.map(Option.flatten),
      Effect.timeoutOption("10 seconds"),
      Effect.map(Option.flatten),
    );
  const questions = () =>
    [...db.waits.values()]
      .filter((wait) => wait.requestJson != null && wait.woke === undefined)
      .map(({ runId, name }) => ({ runId, name }));
  // `hookId` is the server's. The newest version of each workflow takes its hooks' requests.
  const hooks = definitions
    .filter((one) => !definitions.some((o) => o.name === one.name && o.version > one.version))
    .flatMap((definition) =>
      definition.triggers.flatMap((trigger) =>
        trigger.kind === "webhook"
          ? [
              {
                definition,
                name: trigger.name,
                id: Workflows.hookId(definition.name, trigger.name),
              },
            ]
          : [],
      ),
    );

  return {
    start: (workflow: string, input: unknown, options: { readonly idempotencyKey: string }) =>
      start(workflow, encoded(workflow, input), options),
    signal: (address: SignalAddress, value: Schema.Json, options: { readonly id: string }) =>
      signal(address, value, options.id),
    questions: Effect.sync(questions),
    hooks: Effect.succeed(
      hooks.map(({ name, id }) => ({
        name,
        path: `/api/hooks/${encodeURIComponent(id)}/${HOOK_TOKEN}`,
      })),
    ),
    // calls.rs `deliver`: the hook's own key, else the sender's delivery id, else a new run.
    deliver: Effect.fnUntraced(function* (delivery: {
      readonly hookId: string;
      readonly token: string;
      readonly request: { readonly headers: Readonly<Record<string, string>> } & Fields;
    }) {
      const hook = hooks.find((one) => one.id === delivery.hookId);
      if (hook === undefined || delivery.token !== HOOK_TOKEN) {
        return Option.none<{ readonly runId: string }>();
      }
      const { name, version } = hook.definition;
      const authored = (yield* bodies.handlers.workflowHookKey({
        definition: loaded.get(`${name}@${version}`),
        hook: hook.name,
        request: delivery.request,
      })) as Fields;
      if ("error" in authored) {
        return yield* new Workflows.WorkflowInputError({
          problem: `The key of hook ${hook.name} could not be read from the request: ${authored.error}`,
        });
      }
      const sent = DELIVERY_HEADERS.find((header) => delivery.request.headers[header]);
      const key =
        authored.value ??
        (sent ? `${sent}:${delivery.request.headers[sent]}` : `delivery-${++ids}-${loads}`);
      return Option.some(
        yield* start(name, encoded(name, delivery.request), {
          idempotencyKey: `hook:${hook.id}:${key}`,
        }),
      );
    }),
    reaches: (runId: string, statuses: ReadonlyArray<WorkflowRunStatus>) =>
      seen(() => {
        const run = db.runs.get(runId);
        return run !== undefined && statuses.includes(run.status)
          ? Option.some({ status: run.status, detail: run.detail, result: run.result })
          : Option.none();
      }),
    asks: (runId: string) =>
      seen(() => Option.fromUndefinedOr(questions().find((asked) => asked.runId === runId)?.name)),
  };
});
