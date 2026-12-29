import * as Cause from "effect/Cause";
import * as Config from "effect/Config";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as PubSub from "effect/PubSub";
import * as Result from "effect/Result";
import * as RpcClientError from "effect/rpc/RpcClientError";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import * as MilestoneHub from "../milestones/MilestoneHub.ts";
import { checkOutput, rejectionText } from "../orchestration-v2/runOutput.ts";
import { ThreadsOwner } from "../orchestration-v2/ThreadsOwner.ts";
import { forkParked } from "../serverActivation.ts";
import * as ServerSettings from "../serverSettings.ts";
import { text, type WorkflowDefinition } from "../workflows/workflow.ts";
import * as WorkflowAgentThreads from "../workflows/WorkflowAgentThreads.ts";
import type * as WorkflowAgents from "../workflows/WorkflowAgents.ts";
import type * as WorkflowEngine from "../workflows/WorkflowEngine.ts";
import * as WorkflowForge from "../workflows/WorkflowForge.ts";
import * as WorkflowRuntime from "../workflows/WorkflowRuntime.ts";
import * as Workflows from "../workflows/Workflows.ts";
import * as WorkflowStore from "../workflows/WorkflowStore.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { wireInput } from "./OrtresdTables.ts";
import * as OrtresdWorkflowBodies from "./OrtresdWorkflowBodies.ts";

/**
 * When ortresd started this server it holds the one `Workflows`: it reads the definition files
 * and the runs, for its own clients and for everyone here. A definition is TypeScript, so this
 * server loads the files and runs their code. Whoever runs the threads also runs and writes the
 * runs: ortresd, or an engine here that ortresd sends every change to.
 */

type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown>>>;

/** What ortresd asks of this server's workflows, filled once their services are built. */
const Collaborators = Context.Reference<{ handlers: Handlers | null }>(
  "ortres/ortresd/OrtresdWorkflows/Collaborators",
  { defaultValue: () => ({ handlers: null }) },
);

/** Every one may wait for a workflow's own code or for ortresd, so none takes a slot or a deadline. */
export const REQUESTS = [
  "workflowLoad",
  "workflowBuild",
  "workflowClose",
  "workflowCall",
  "workflowEncode",
  "workflowHookKey",
  "workflowCheckOutput",
  "workflowSkippedRunsKept",
  "workflowMilestone",
  "workflowJob",
  "workflowJobStop",
] as const;

export const makeHandlers = Effect.gen(function* () {
  const collaborators = yield* Collaborators;
  return Object.fromEntries(
    REQUESTS.map((tag) => [
      tag,
      (payload: unknown) =>
        Effect.suspend(
          () =>
            collaborators.handlers?.[tag]?.(payload) ?? Effect.die("Workflows are not ready yet"),
        ),
    ]),
  ) as Handlers;
});

const ACTIVATE_RETRY = Duration.seconds(2);
const UNANSWERED = "The server did not answer. Look at the workflow run before trying again.";
const definitionsOverride = Config.String("ORTRES_WORKFLOWS").pipe(Config.option);
const isUnanswered = Schema.is(RpcClientError.RpcClientError);

type Fields = Readonly<Record<string, unknown>>;
const decodeLoad = Schema.decodeUnknownEffect(
  Schema.Struct({ module: Schema.String, load: Schema.Number }),
);
const decodeBuild = Schema.decodeUnknownEffect(
  Schema.Struct({ definitions: Schema.Array(Schema.String) }),
);
const decodeCall = Schema.decodeUnknownEffect(
  Schema.Struct({ method: Schema.String, args: Schema.Unknown }),
);
const decodeCheck = Schema.decodeUnknownEffect(
  Schema.Struct({ schema: Schema.Record(Schema.String, Schema.Json), json: Schema.String }),
);

/** What ortresd keeps of a definition. The rest is its code. */
const describe = (id: string, definition: WorkflowDefinition) =>
  wireInput({
    id,
    name: definition.name,
    version: definition.version,
    resumeAfterMs: definition.resumeAfter.map((rest) =>
      Math.min(Duration.toMillis(Duration.fromInputUnsafe(rest)), Number.MAX_SAFE_INTEGER),
    ),
    triggers: definition.triggers.map((trigger) =>
      trigger.kind === "webhook" ? { kind: trigger.kind, name: trigger.name } : { ...trigger },
    ),
    asks: definition.asks,
    hasOnEnd: definition.onEnd !== undefined,
  });

/** Runs `method` of this server's own engine, for ortresd. */
const callHere = (
  workflows: Workflows.Workflows["Service"],
  method: string,
  input: unknown,
): Effect.Effect<unknown, Workflows.WorkflowError> => {
  const args = input as Fields;
  const runId = String(args.runId);
  switch (method) {
    case "start":
      return workflows.start(String(args.workflow), args.input, args.options as never);
    case "signal":
      return workflows.signal(
        args.address as never,
        args.value as Schema.Json,
        args.options as never,
      );
    case "answer":
      return workflows.answer(runId, String(args.name), args.value as Schema.Json);
    case "resume":
      return workflows.resume(runId);
    case "cancel":
      return workflows.cancel(runId, args.reason as string | undefined);
    case "hooks":
      return workflows.hooks;
    case "deliver":
      return Effect.map(workflows.deliver(args as never), Option.getOrNull);
    case "storeSet":
      return workflows.storeSet(String(args.key), args.value as Schema.Json);
    case "storeDelete":
      return workflows.storeDelete(String(args.key));
    case "sweep":
      return workflows.sweep;
    default:
      return Effect.die(`Unknown call of ortresd: ${method}`);
  }
};

const makeCollaboratorHandlers = Effect.fn("OrtresdWorkflows.makeCollaboratorHandlers")(
  function* () {
    const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
    const settings = yield* ServerSettings.ServerSettingsService;
    const hub = yield* Effect.serviceOption(MilestoneHub.MilestoneHub);
    const bodies = yield* OrtresdWorkflowBodies.make().pipe(
      Effect.provide(WorkflowAgentThreads.layer),
    );
    const outer = yield* Scope.Scope;
    const context = yield* Effect.context<
      | Layer.Services<typeof WorkflowAgentThreads.layer>
      | Exclude<
          Layer.Services<ReturnType<typeof WorkflowEngine.layer>>,
          WorkflowAgents.WorkflowAgents | WorkflowForge.WorkflowForge
        >
      | Path.Path
    >();
    const forge = Layer.succeed(WorkflowForge.WorkflowForge, yield* WorkflowForge.WorkflowForge);

    const definitions = new Map<string, WorkflowDefinition>();
    let known = 0;
    const load = Effect.fn("OrtresdWorkflows.load")(function* (payload: unknown) {
      const input = yield* Effect.orDie(decodeLoad(payload));
      const loaded = yield* Effect.result(
        WorkflowRuntime.loadDefinitions(input.module, input.load).pipe(
          Effect.provideContext(context),
        ),
      );
      if (Result.isFailure(loaded)) {
        const { cause } = loaded.failure;
        return {
          error: { cause: text(cause), stack: cause instanceof Error ? (cause.stack ?? "") : "" },
        };
      }
      const described: Array<unknown> = [];
      for (const definition of loaded.success) {
        const id = `definition-${++known}`;
        definitions.set(id, definition);
        yield* bodies.register(id, definition);
        described.push(describe(id, definition));
      }
      return { definitions: described };
    });

    // ortresd hears of each run the engine here changes, several at a time in a burst.
    const layerStore = Layer.effectDiscard(
      Effect.gen(function* () {
        const store = yield* WorkflowStore.WorkflowStore;
        const changes = yield* PubSub.subscribe(store.changes);
        yield* PubSub.takeAll(changes).pipe(
          Effect.flatMap((runIds) =>
            ortresd["internal.workflows.changed"]({ runIds: [...new Set(runIds)] }),
          ),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.interrupt
              : Effect.logDebug("ortresd did not hear of a workflow run's change", cause),
          ),
          Effect.forever,
          Effect.forkScoped,
        );
      }),
    ).pipe(Layer.provideMerge(WorkflowStore.layer));

    const building = yield* Semaphore.make(1);
    let engine:
      | { readonly workflows: Workflows.Workflows["Service"]; readonly scope: Scope.Closeable }
      | undefined;
    const close = Effect.suspend(() => {
      const open = engine;
      engine = undefined;
      return open === undefined ? Effect.void : Scope.close(open.scope, Exit.void);
    });
    const build = Effect.fn("OrtresdWorkflows.build")(
      function* (payload: unknown) {
        const input = yield* Effect.orDie(decodeBuild(payload));
        yield* close;
        const { layer: layerEngine } = yield* Effect.promise(
          (): Promise<typeof WorkflowEngine> => import("../workflows/WorkflowEngine.ts"),
        );
        const scope = yield* Scope.fork(outer);
        const built = yield* Layer.build(
          layerEngine(
            input.definitions.flatMap((id) => definitions.get(id) ?? []),
            layerStore,
          ).pipe(Layer.provide(WorkflowAgentThreads.layer), Layer.provide(forge)),
        ).pipe(Scope.provide(scope), Effect.provideContext(context), Effect.exit);
        if (Exit.isFailure(built)) {
          yield* Scope.close(scope, Exit.void);
          return { error: text(Cause.squash(built.cause)) };
        }
        engine = { scope, workflows: Context.get(built.value, Workflows.Workflows) };
        return null;
      },
      building.withPermits(1),
      Effect.uninterruptible,
    );

    const call = Effect.fn("OrtresdWorkflows.call")(function* (payload: unknown) {
      const { method, args } = yield* Effect.orDie(decodeCall(payload));
      if (engine === undefined) return yield* Effect.die("The workflow engine is not up");
      const answer = yield* Effect.result(callHere(engine.workflows, method, args));
      return Result.isSuccess(answer)
        ? { value: answer.success ?? null }
        : { error: { ...answer.failure, _tag: answer.failure._tag } };
    });

    return {
      workflowLoad: load,
      workflowBuild: build,
      workflowClose: () => building.withPermits(1)(Effect.uninterruptible(Effect.as(close, null))),
      workflowCall: call,
      workflowEncode: bodies.encode,
      workflowHookKey: bodies.hookKey,
      workflowCheckOutput: Effect.fnUntraced(function* (payload) {
        const { schema, json } = yield* Effect.orDie(decodeCheck(payload));
        const checked = yield* checkOutput(schema, json);
        return Result.isSuccess(checked)
          ? { value: null }
          : { error: rejectionText(checked.failure) };
      }),
      workflowSkippedRunsKept: () =>
        settings.getSettings.pipe(
          Effect.map((current) => current.workflowSkippedRunsKept),
          Effect.orElseSucceed(() => null),
        ),
      workflowMilestone: (payload) =>
        Option.match(hub, {
          onNone: () => Effect.succeed(null),
          onSome: (milestones) =>
            Effect.as(
              milestones.publish(payload as Parameters<typeof milestones.publish>[0]),
              null,
            ),
        }),
      workflowJob: bodies.start,
      workflowJobStop: bodies.stop,
    } satisfies Record<(typeof REQUESTS)[number], Handlers[string]>;
  },
);

/** `Workflows` and its files as ortresd serves them. */
const makeRemote = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
  const call = <A, E extends Workflows.WorkflowError = Workflows.WorkflowError>(
    method: string,
    args: Fields = {},
  ): Effect.Effect<A, E> =>
    ortresd["internal.workflows.call"]({ method, args: wireInput(args) }).pipe(
      Effect.mapError(() => new Workflows.WorkflowInputError({ problem: UNANSWERED }) as E),
      Effect.flatMap((answer) =>
        "error" in answer
          ? Effect.fail(OrtresdWorkflowBodies.workflowError(answer.error) as E)
          : Effect.succeed(answer.value as A),
      ),
    );
  type Refused = Workflows.WorkflowInputError;
  type Shown = Effect.Success<ReturnType<Workflows.Workflows["Service"]["get"]>>;
  // A subscriber outlives a lost connection: the next one starts with the present state.
  const lasting = <A>(stream: Stream.Stream<A, RpcClientError.RpcClientError>) =>
    stream.pipe(Stream.retry(Schedule.spaced(ACTIVATE_RETRY)), Stream.orDie);
  const service = Workflows.Workflows.of({
    start: Effect.fn("Workflows.start")((workflow, input, options) =>
      call<{ readonly runId: string }>("start", { workflow, input, options: { ...options } }),
    ),
    signal: Effect.fn("Workflows.signal")((address, value, options) =>
      call<"delivered" | "buffered", Refused>("signal", {
        address,
        value,
        options: OrtresdWorkflowBodies.signalOptions(options),
      }),
    ),
    answer: Effect.fn("Workflows.answer")((runId, name, value) =>
      Effect.asVoid(call<null, Refused>("answer", { runId, name, value })),
    ),
    resume: Effect.fn("Workflows.resume")((runId) => Effect.asVoid(call("resume", { runId }))),
    cancel: Effect.fn("Workflows.cancel")((runId, reason) =>
      Effect.asVoid(call("cancel", { runId, reason })),
    ),
    get: Effect.fn("Workflows.get")((runId) =>
      call<Shown, Workflows.WorkflowRunNotFoundError | Refused>("get", { runId }),
    ),
    list: Effect.fn("Workflows.list")((filter) =>
      call<ReadonlyArray<WorkflowStore.WorkflowRun>, Refused>("list", { ...filter }),
    ),
    waitFor: Effect.fn("Workflows.waitFor")((runId, done) =>
      lasting(ortresd["internal.workflows.run"]({ runId })).pipe(
        Stream.map((run) => run as WorkflowStore.WorkflowRun),
        Stream.filter(done),
        Stream.runHead,
        Effect.flatMap(Option.match({ onNone: () => Effect.never, onSome: Effect.succeed })),
      ),
    ),
    questions: call("questions"),
    unfinished: Effect.orElseSucceed(call("unfinished"), () => []),
    hooks: call("hooks"),
    deliver: Effect.fn("Workflows.deliver")((delivery) =>
      Effect.map(
        call<{ readonly runId: string } | null>("deliver", { ...delivery }),
        Option.fromNullOr,
      ),
    ),
    stored: Effect.fn("Workflows.stored")((prefix) =>
      call<ReadonlyArray<{ readonly key: string; readonly value: Schema.Json }>, Refused>(
        "stored",
        { prefix },
      ),
    ),
    storeSet: Effect.fn("Workflows.storeSet")((key, value) =>
      Effect.asVoid(call<null, Refused>("storeSet", { key, value })),
    ),
    storeDelete: Effect.fn("Workflows.storeDelete")((key) =>
      Effect.asVoid(call<null, Refused>("storeDelete", { key })),
    ),
    watch: lasting(ortresd["internal.workflows.watch"]()),
    counts: lasting(ortresd["internal.workflows.counts"]()),
    sweep: Effect.ignore(call("sweep")),
  });
  return Context.make(Workflows.Workflows, service).pipe(
    Context.add(
      WorkflowRuntime.WorkflowDefinitions,
      WorkflowRuntime.WorkflowDefinitions.of({
        read: Effect.orDie(ortresd["internal.workflows.definitions"]()),
        save: Effect.fn("WorkflowDefinitions.save")((name, source) =>
          Effect.orDie(ortresd["internal.workflows.saveDefinition"]({ name, source })),
        ),
        remove: Effect.fn("WorkflowDefinitions.remove")((name) =>
          Effect.orDie(ortresd["internal.workflows.deleteDefinition"]({ name })),
        ),
      }),
    ),
  );
});

type Served = Context.Context<Workflows.Workflows | WorkflowRuntime.WorkflowDefinitions>;

/** Both services of `served`, for callers that may come before it is known. */
const awaiting = (served: Effect.Effect<Served>): Served => {
  const workflows = Effect.map(served, Context.get(Workflows.Workflows));
  const files = Effect.map(served, Context.get(WorkflowRuntime.WorkflowDefinitions));
  return Context.make(
    Workflows.Workflows,
    Workflows.Workflows.of({
      start: Effect.fn("Workflows.start")((...input) =>
        Effect.flatMap(workflows, (service) => service.start(...input)),
      ),
      signal: Effect.fn("Workflows.signal")((...input) =>
        Effect.flatMap(workflows, (service) => service.signal(...input)),
      ),
      answer: Effect.fn("Workflows.answer")((...input) =>
        Effect.flatMap(workflows, (service) => service.answer(...input)),
      ),
      resume: Effect.fn("Workflows.resume")((...input) =>
        Effect.flatMap(workflows, (service) => service.resume(...input)),
      ),
      cancel: Effect.fn("Workflows.cancel")((...input) =>
        Effect.flatMap(workflows, (service) => service.cancel(...input)),
      ),
      get: Effect.fn("Workflows.get")((...input) =>
        Effect.flatMap(workflows, (service) => service.get(...input)),
      ),
      list: Effect.fn("Workflows.list")((...input) =>
        Effect.flatMap(workflows, (service) => service.list(...input)),
      ),
      waitFor: Effect.fn("Workflows.waitFor")((...input) =>
        Effect.flatMap(workflows, (service) => service.waitFor(...input)),
      ),
      questions: Effect.flatMap(workflows, (service) => service.questions),
      unfinished: Effect.flatMap(workflows, (service) => service.unfinished),
      hooks: Effect.flatMap(workflows, (service) => service.hooks),
      deliver: Effect.fn("Workflows.deliver")((...input) =>
        Effect.flatMap(workflows, (service) => service.deliver(...input)),
      ),
      stored: Effect.fn("Workflows.stored")((...input) =>
        Effect.flatMap(workflows, (service) => service.stored(...input)),
      ),
      storeSet: Effect.fn("Workflows.storeSet")((...input) =>
        Effect.flatMap(workflows, (service) => service.storeSet(...input)),
      ),
      storeDelete: Effect.fn("Workflows.storeDelete")((...input) =>
        Effect.flatMap(workflows, (service) => service.storeDelete(...input)),
      ),
      watch: Stream.unwrap(Effect.map(workflows, (service) => service.watch)),
      counts: Stream.unwrap(Effect.map(workflows, (service) => service.counts)),
      sweep: Effect.flatMap(workflows, (service) => service.sweep),
    }),
  ).pipe(
    Context.add(
      WorkflowRuntime.WorkflowDefinitions,
      WorkflowRuntime.WorkflowDefinitions.of({
        read: Effect.flatMap(files, (service) => service.read),
        save: Effect.fn("WorkflowDefinitions.save")((...input) =>
          Effect.flatMap(files, (service) => service.save(...input)),
        ),
        remove: Effect.fn("WorkflowDefinitions.remove")((...input) =>
          Effect.flatMap(files, (service) => service.remove(...input)),
        ),
      }),
    ),
  );
};

/** Whether ortresd took it. Anything but its deferral is asked again. */
const untilAnswered = Effect.fn("OrtresdWorkflows.untilAnswered")(function* <E>(
  ask: Effect.Effect<null, E>,
) {
  while (true) {
    const exit = yield* Effect.exit(ask);
    if (Exit.isSuccess(exit)) return true;
    if (OrtresdInternal.isDeferral(exit.cause)) return false;
    const lost = Option.exists(Cause.findErrorOption(exit.cause), isUnanswered);
    yield* (lost ? Effect.logDebug : Effect.logWarning)("ortresd did not take the workflows", {
      cause: exit.cause,
    });
    yield* Effect.sleep(ACTIVATE_RETRY);
  }
});

/** `local` runs only when ortresd leaves workflows to this server. */
export const layerOver = <E, R>(
  local: Layer.Layer<Workflows.Workflows | WorkflowRuntime.WorkflowDefinitions, E, R>,
) =>
  Layer.effectContext(
    Effect.gen(function* () {
      const ortresd = yield* OrtresdInternal.OrtresdThreadCalls;
      const settings = yield* ServerSettings.ServerSettingsService;
      const config = yield* ServerConfig.ServerConfig;
      const threadsOwner = yield* ThreadsOwner;
      const target = Option.getOrElse(yield* definitionsOverride, () => config.workflowsDir);
      const collaborators = yield* Collaborators;
      collaborators.handlers = yield* makeCollaboratorHandlers();
      const remote = yield* makeRemote;
      const served = yield* Deferred.make<Served, E>();
      const changes = yield* settings.subscribeChanges;
      const enabled = settings.getSettings.pipe(
        Effect.map((current) => current.workflowsEnabled),
        Effect.orElseSucceed(() => false),
      );
      yield* forkParked(
        Effect.gen(function* () {
          const owns = yield* untilAnswered(
            Effect.flatMap(enabled, (on) =>
              ortresd["internal.workflows.activate"]({ target, enabled: on, threadsOwner }),
            ),
          );
          if (!owns) {
            yield* Deferred.complete(served, Layer.build(local));
            return;
          }
          yield* Deferred.succeed(served, remote);
          yield* Stream.concat(
            Stream.fromEffect(enabled),
            Stream.map(changes, (current) => current.workflowsEnabled),
          ).pipe(
            Stream.runForEach((on) =>
              untilAnswered(ortresd["internal.workflows.turn"]({ enabled: on })),
            ),
          );
        }),
      );
      return awaiting(Effect.orDie(Deferred.await(served)));
    }),
  );

/** `Workflows` and its definition files, served by ortresd when it started this server. */
export const layer = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => WorkflowRuntime.layer,
      onSome: () =>
        layerOver(WorkflowRuntime.layer).pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
