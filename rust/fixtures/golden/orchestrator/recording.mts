// What a sequence is written with: every method performs one operation, waits until the
// orchestrator is idle again, and records the operation with its outcome and the rows it changed.
import { changesBetween, makeReadTables, type Tables } from "./tables.mts";
import {
  contracts,
  Cause,
  DateTime,
  DispatchModeLimit,
  Effect,
  EffectOutbox,
  EventSink,
  Exit,
  makeWorld,
  Option,
  Orchestrator,
  ProjectionStore,
  ProviderRuntimeRecoveryService,
  Schema,
  SqlClient,
  START,
  type WorldOptions,
} from "./world.mts";

type Any = any;

export interface Sequence {
  readonly name: string;
  /** The TypeScript test the sequence follows. */
  readonly from: string;
  readonly options?: WorldOptions;
  readonly run: (w: Recording) => Generator<Any, void, Any>;
}

const publicTypes = new Set(
  contracts.OrchestrationV2Command.members.map((member: Any) => member.fields.type.literal),
);
const decodeCommand = Schema.decodeUnknownSync(
  Schema.toCodecJson(contracts.OrchestrationV2Command),
);
const decodeEvent = Schema.decodeUnknownSync(contracts.OrchestrationV2DomainEventJson);
const encodeEvent = Schema.encodeSync(contracts.OrchestrationV2DomainEventJson);
const decodeProjectEvent = Schema.decodeUnknownSync(contracts.ApplicationProjectEvent);
const json = (value: Any) => (value === undefined ? null : JSON.parse(JSON.stringify(value)));

/** `cancelDelegatedTask` takes a function; a sequence gives the commands it sends instead. */
const argument = (value: Any) =>
  Array.isArray(value?.stopDescendants)
    ? {
        ...value,
        stopDescendants: (dispatch: Any) =>
          Effect.forEach(value.stopDescendants, dispatch, { discard: true }),
      }
    : value;

/** An error as the replay compares it: its fields, with nested errors in the same form. */
const errorJson = (error: Any): Any => {
  if (typeof error?._tag !== "string")
    return error instanceof Error ? { message: error.message } : json(error);
  const { _tag, message } = error;
  const fields = Object.fromEntries(
    Object.keys(error)
      .filter((key) => !["_tag", "message", "stack", "name", "cause"].includes(key))
      .map((key) => [key, json(error[key])]),
  );
  return {
    _tag,
    message,
    ...fields,
    ...(error.cause === undefined ? {} : { cause: errorJson(error.cause) }),
  };
};

export type Recording = ReturnType<typeof makeRecording>;

const makeRecording = (world: ReturnType<typeof makeWorld>, services: Any) => {
  const { orchestrator, sink, outbox, projections, readTables, recovery } = services;
  const lines: Array<Any> = [];
  let before: Tables = services.tables;
  let seededEvents = 0;

  /** Performs one operation. The clock moves a second first, so every operation has its own time. */
  const perform = Effect.fnUntraced(function* (operation: Any, effect: Any) {
    world.advance(1000);
    const at = world.now() - START;
    const exit = yield* Effect.exit(effect);
    yield* world.idle;
    const after: Tables = yield* readTables;
    const continuations = world.continuations.splice(0).map(json);
    const line = {
      ...operation,
      at,
      ...(Exit.isSuccess(exit) ? { result: exit.value } : { error: {} }),
      ...(continuations.length === 0 ? {} : { continuations }),
      changes: changesBetween(before, after),
    };
    if (!Exit.isSuccess(exit)) {
      const failure = Cause.findErrorOption(exit.cause);
      if (Option.isNone(failure)) throw new Error(Cause.pretty(exit.cause));
      line.error = errorJson(failure.value);
    }
    before = after;
    lines.push(line);
    return line;
  });

  const w = {
    lines,
    DateTime,
    /** The time of the last operation. */
    now: () => DateTime.makeUnsafe(world.now()),
    iso: () => new Date(world.now()).toISOString(),
    /** Moves the clock further than the second between two operations. */
    advance: (millis: number) => world.advance(millis),
    warnings: world.warnings,

    /** Sends a command. `fails` names the error it must end with; without it, it must succeed. */
    dispatch: Effect.fnUntraced(function* (
      input: Any,
      options: { readonly fails?: string; readonly limit?: Any } = {},
    ) {
      const command = publicTypes.has(input.type) ? decodeCommand(json(input)) : input;
      const sent = orchestrator.dispatch(command).pipe(
        Effect.map((result: Any) => ({
          sequence: result.sequence,
          events: result.storedEvents.map(({ sequence }: Any) => sequence),
          ...(result.replayed === undefined ? {} : { replayed: result.replayed }),
        })),
      );
      const line = yield* perform(
        {
          op: "dispatch",
          ...(options.limit === undefined ? {} : { limit: options.limit }),
          command: json(command),
        },
        options.limit === undefined
          ? sent
          : sent.pipe(Effect.provideService(DispatchModeLimit.DispatchModeLimit, options.limit)),
      );
      if (line.error?._tag !== options.fails)
        throw new Error(`${command.commandId}: ${JSON.stringify(line.error ?? line.result)}`);
      return line;
    }),

    /** Stores events as the provider side does, which the orchestrator's reactions then see. */
    write: Effect.fnUntraced(function* (events: ReadonlyArray<Any>, commandId?: string) {
      const decoded = events.map((event) =>
        decodeEvent(json({ id: `event:seeded:${++seededEvents}`, occurredAt: w.now(), ...event })),
      );
      const input = commandId === undefined ? {} : { commandId };
      yield* perform(
        { op: "write", ...input, events: decoded.map(encodeEvent) },
        Effect.map(sink.write({ ...input, events: decoded }), (stored: Any) =>
          stored.map(({ sequence }: Any) => sequence),
        ),
      );
    }),

    /** Creates a project, or changes one with `type: "project.meta-updated"`. */
    project: Effect.fnUntraced(function* (projectId: string, payload: Any = {}, type?: string) {
      const at = new Date(world.now() + 1000).toISOString();
      const event = {
        eventId: `event:project:${++seededEvents}`,
        aggregateKind: "project",
        aggregateId: projectId,
        occurredAt: at,
        commandId: `command:project:${seededEvents}`,
        causationEventId: null,
        correlationId: null,
        metadata: {},
        type: type ?? "project.created",
        payload:
          type === undefined
            ? {
                projectId,
                title: "Project",
                workspaceRoot: `/work/${projectId}`,
                defaultModelSelection: null,
                scripts: [],
                createdAt: at,
                updatedAt: at,
                ...payload,
              }
            : { projectId, updatedAt: at, ...payload },
      };
      const { sequence: _, ...decoded } = decodeProjectEvent({ ...event, sequence: 0 });
      const input = {
        commandId: event.commandId,
        projectId,
        commandType: event.type,
      };
      yield* perform(
        { op: "project", ...input, event },
        Effect.map(
          sink.commitProjectCommand({
            ...input,
            acceptedAt: DateTime.makeUnsafe(at),
            event: decoded,
          }),
          ({ committed }: Any) => committed,
        ),
      );
    }),

    /**
     * Sets what `ProviderSessionManager.get` answers from now on, null for a session that is not
     * alive. `backgroundWork` names the provider threads with work in the background.
     */
    session: (
      providerSessionId: string,
      state: null | {
        readonly instanceId: string;
        readonly appliesModelSelection?: boolean;
        readonly backgroundWork?: ReadonlyArray<string>;
      },
    ) =>
      Effect.sync(() => {
        if (state === null) world.sessions.delete(providerSessionId);
        else world.sessions.set(providerSessionId, state);
        lines.push({ op: "session", providerSessionId, state });
      }),

    /** Claims the outbox's next effect and settles it as the effect worker does. */
    runEffect: Effect.fnUntraced(function* (
      expectedType: string,
      outcome: { readonly error?: string; readonly retryAfterMs?: number } = {},
    ) {
      const workerId = "worker";
      let claimed: Any;
      yield* perform(
        { op: "claim", workerId },
        Effect.map(outbox.claimNext({ workerId }), (effect: Any) => {
          claimed = Option.getOrNull(effect);
          return claimed?.id ?? null;
        }),
      );
      if (claimed?.request.type !== expectedType)
        throw new Error(`claimed ${claimed?.request.type} instead of ${expectedType}`);
      const settle = { effectId: claimed.id, workerId };
      if (outcome.error === undefined)
        yield* perform({ op: "succeed", ...settle }, outbox.succeed(settle));
      else if (outcome.retryAfterMs === undefined) {
        const input = { ...settle, error: outcome.error };
        yield* perform({ op: "fail", ...input }, outbox.fail(input));
      } else {
        const input = { ...settle, error: outcome.error, delayMs: outcome.retryAfterMs };
        yield* perform({ op: "retry", ...input }, outbox.retry(input));
      }
      return claimed;
    }),

    /** Calls another method of the service with these arguments. `fails` is as in `dispatch`. */
    call: Effect.fnUntraced(function* (
      method: string,
      args: ReadonlyArray<Any> = [],
      options: { readonly fails?: string } = {},
    ) {
      const target = orchestrator[method];
      const line = yield* perform(
        { op: "call", method, args: args.map(json) },
        Effect.map(typeof target === "function" ? target(...args.map(argument)) : target, json),
      );
      if (line.error?._tag !== options.fails)
        throw new Error(`${method}: ${JSON.stringify(line.error ?? line.result)}`);
      return line.result;
    }),

    /**
     * What a server does with the work of the one before it. `prepare` and `shutdown` are what that
     * one did when it was asked to quit; after a crash there is only `startup`.
     */
    recover: (step: "prepare" | "shutdown" | "startup") =>
      perform(
        { op: "recover", step },
        Effect.map(
          step === "prepare" ? recovery.prepareForShutdown : recovery.reconcile(step),
          json,
        ),
      ),

    /** The thread as its readers see it, to build the next event from. Not recorded. */
    projection: (threadId: string): Any => projections.getThreadProjection(threadId),
    run: Effect.fnUntraced(function* (threadId: string, ordinal = 1) {
      const { runs } = yield* projections.getThreadProjection(threadId);
      const run = runs.find((candidate: Any) => candidate.ordinal === ordinal);
      if (run === undefined) throw new Error(`${threadId} has no run ${ordinal}`);
      return run;
    }),
  };
  return w;
};

/** Which parts of the port a line needs. `message.dispatch` is told apart by what it did. */
const usesOf = (line: Any, runStatus: Map<string, string>): Array<string> => {
  const uses: Array<string> = [];
  const runs = Object.entries(line.changes?.orchestration_v2_projection_runs ?? {}) as Any;
  const created = runs.filter(([id]: Any) => !runStatus.has(id));
  if (line.op === "call") uses.push(line.method);
  if (line.op === "dispatch") {
    const { type } = line.command;
    uses.push(type);
    if (type === "message.dispatch" || line.command.initialMessage !== undefined) {
      const handoff =
        line.changes?.orchestration_v2_projection_context_handoffs !== undefined ||
        line.changes?.orchestration_v2_projection_context_transfers !== undefined;
      const statuses = created.map(([, row]: Any) => row.status);
      if (handoff) uses.push("message:handoff");
      if (statuses.includes("queued")) uses.push("message:queue");
      if (statuses.includes("preparing")) uses.push("message:defer");
      if (statuses.includes("starting") && !handoff) uses.push("message:start");
      if (statuses.length === 0)
        uses.push(line.error === undefined ? "message:join" : "message:refuse");
    }
  }
  for (const [id, row] of runs) {
    if (runStatus.get(id) === "queued" && row?.status !== undefined && row.status !== "queued")
      uses.push(row.status === "starting" ? "queue:start" : "queue:end");
    if (row?.status !== undefined) runStatus.set(id, row.status);
  }
  return uses;
};

export const record = async (sequence: Sequence, lot: string) => {
  const world = makeWorld(sequence.options ?? {});
  let lines: Array<Any> = [];
  await world.run(
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      // The migrations stamp these with the real time before anything recorded here runs.
      yield* sql.unsafe("UPDATE effect_sql_migrations SET created_at = '2026-05-01 00:00:00'");
      yield* sql.unsafe(
        "UPDATE orchestration_v2_projection_metadata SET updated_at = '2026-05-01T00:00:00.000Z'",
      );
      const readTables = yield* makeReadTables(Effect, SqlClient);
      const orchestrator = yield* Orchestrator.OrchestratorV2;
      yield* world.idle;
      const w = makeRecording(world, {
        orchestrator,
        sink: yield* EventSink.EventSinkV2,
        outbox: yield* EffectOutbox.EffectOutboxV2,
        projections: yield* ProjectionStore.ProjectionStoreV2,
        recovery: yield* ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService,
        readTables,
        tables: yield* readTables,
      });
      yield* Effect.gen(() => sequence.run(w));
      lines = w.lines;
    }),
  );
  if (world.warnings.length > 0) throw new Error(`warnings: ${world.warnings.join("\n")}`);
  const runStatus = new Map<string, string>();
  const uses = new Set(lines.flatMap((line) => usesOf(line, runStatus)));
  return [
    {
      sequence: sequence.name,
      lot,
      from: sequence.from,
      uses: [...uses].toSorted(),
      ...(sequence.options === undefined ? {} : { options: sequence.options }),
    },
    ...lines,
  ];
};
