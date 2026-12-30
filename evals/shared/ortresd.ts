// Eval-only: it runs `ortresd model-text`, so an eval measures the text and code the server runs.
// @effect-diagnostics nodeBuiltinImport:off
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";

const BUILD =
  "Build it with `cargo build --locked -p ortresd` in rust/, or set ORTRES_ORTRESD_PATH to a debug build. `vp test` drops ORTRES_* variables unless ORTRES_TEST_KEEP_PROVIDER_ENV=1, so tests find only rust/target/debug.";

export class OrtresdError extends Schema.TaggedError<OrtresdError>()("OrtresdError", {
  op: Schema.String,
  reason: Schema.String,
}) {
  override get message(): string {
    return `ortresd ${this.op}: ${this.reason}`;
  }
}

const Message = Schema.fromJsonString(
  Schema.Struct({
    id: Schema.NullOr(Schema.Number),
    result: Schema.optionalKey(Schema.Unknown),
    error: Schema.optionalKey(Schema.String),
    ask: Schema.optionalKey(
      Schema.Struct({ call: Schema.Number, method: Schema.String, payload: Schema.Unknown }),
    ),
  }),
);
const decodeMessage = Schema.decodeUnknownOption(Message);
const encodeLine = Schema.encodeSync(Schema.fromJsonString(Schema.Unknown));

/** What reaches the request that is waiting: a line of its own, or why none will come. */
type Event = typeof Message.Type | { readonly stopped: string };

/** Answers an `ask` with the eval's world. A failure goes back to ortresd as the call's error. */
export type Answers<R> = (method: string, payload: unknown) => Effect.Effect<unknown, unknown, R>;

export interface Ortresd {
  readonly ask: <R = never>(
    op: string,
    input: unknown,
    answers?: Answers<R>,
  ) => Effect.Effect<unknown, OrtresdError, R>;
}

/** The debug `ortresd` to run, or undefined when none is built. */
export const ortresdPath = (): string | undefined => {
  const built = NodePath.join(import.meta.dirname, "../../rust/target/debug/ortresd");
  const paths = process.env.ORTRES_ORTRESD_PATH
    ? [process.env.ORTRES_ORTRESD_PATH]
    : [built, `${built}.exe`];
  return paths.find((path) => NodeFS.existsSync(path));
};

/** One `ortresd model-text` process, which ends with the scope. */
export const openOrtresd = Effect.fn("evals.openOrtresd")(function* (): Effect.fn.Return<
  Ortresd,
  OrtresdError,
  Scope.Scope
> {
  const path = ortresdPath();
  if (path === undefined) {
    return yield* new OrtresdError({ op: "start", reason: `no ortresd binary. ${BUILD}` });
  }
  const waiting = new Map<number, Queue.Queue<Event>>();
  let stopped: string | undefined;
  const stop = (reason: string) => {
    stopped ??= reason;
    for (const queue of waiting.values()) Queue.offerUnsafe(queue, { stopped });
  };
  const child = yield* Effect.acquireRelease(
    Effect.sync(() =>
      NodeChildProcess.spawn(path, ["model-text"], { stdio: ["pipe", "pipe", "inherit"] }),
    ),
    (child) =>
      Effect.sync(() => {
        child.stdin.end();
        child.kill();
      }),
  );
  child.on("error", (error) => stop(`could not start ${path}: ${error.message}. ${BUILD}`));
  child.stdin.on("error", (error) => stop(`could not write to it: ${error.message}`));
  child.on("close", (code) => stop(`it ended with ${code}. A release build has no model-text.`));
  NodeReadline.createInterface({ input: child.stdout }).on("line", (line) => {
    const message = Option.getOrUndefined(decodeMessage(line));
    if (message === undefined) return stop(`it wrote a line that is not an answer: ${line}`);
    if (message.id === null) return stop(message.error ?? "it could not read a request");
    const queue = waiting.get(message.id);
    if (queue !== undefined) Queue.offerUnsafe(queue, message);
  });
  const send = (message: unknown) =>
    Effect.sync(() => {
      child.stdin.write(`${encodeLine(message)}\n`);
    });

  let lastId = 0;
  const run = Effect.fn("Ortresd.ask")(function* <R>(
    answering: Scope.Scope,
    op: string,
    input: unknown,
    answers: Answers<R> | undefined,
  ): Effect.fn.Return<unknown, OrtresdError, R> {
    const id = ++lastId;
    const events = yield* Queue.unbounded<Event>();
    yield* Scope.addFinalizer(
      answering,
      Effect.sync(() => waiting.delete(id)),
    );
    waiting.set(id, events);
    if (stopped !== undefined) return yield* new OrtresdError({ op, reason: stopped });
    yield* send({ id, op, input });
    while (true) {
      const event = yield* Queue.take(events);
      if ("stopped" in event) return yield* new OrtresdError({ op, reason: event.stopped });
      const { ask: asked, error, result } = event;
      if (asked === undefined) {
        if (error !== undefined) return yield* new OrtresdError({ op, reason: error });
        return result;
      }
      if (answers === undefined) {
        return yield* new OrtresdError({ op, reason: `nothing answers ${asked.method}` });
      }
      // The error is whatever the world fails with; ortresd gets it as JSON.
      // @effect-diagnostics-next-line anyUnknownInErrorContext:off
      yield* answers(asked.method, asked.payload).pipe(
        Effect.matchCauseEffect({
          onSuccess: (value) => send({ reply: asked.call, result: value ?? null }),
          onFailure: (cause) => {
            const failure = Cause.findErrorOption(cause);
            if (Option.isSome(failure)) {
              return send({ reply: asked.call, error: failure.value ?? null });
            }
            const reason = `answering ${asked.method} failed: ${Cause.pretty(cause)}`;
            return Effect.sync(() => {
              Queue.offerUnsafe(events, { stopped: reason });
            });
          },
        }),
        Effect.forkIn(answering),
      );
    }
  });
  const ask = <R = never>(op: string, input: unknown, answers?: Answers<R>) =>
    Effect.acquireUseRelease(
      Scope.make(),
      (answering) => run(answering, op, input, answers),
      (answering) => Scope.close(answering, Exit.void),
    );

  return { ask };
});
