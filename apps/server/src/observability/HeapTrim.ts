// @effect-diagnostics nodeBuiltinImport:off - V8 heap statistics and gc have no Effect equivalent.
import * as NodeV8 from "node:v8";
import * as NodeVM from "node:vm";

import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Ref from "effect/Ref";
import * as Schedule from "effect/Schedule";

const CHECK_EVERY = Duration.seconds(30);
const MIN_HEAP_BYTES = 512 * 1024 * 1024;

/**
 * V8 keeps old space committed after bursts of streaming garbage and shrinks it only when the
 * process goes idle, which a server with hundreds of running threads never does. Once the heap
 * is twice what survived the last trim, a full collection hands the rest back to the system.
 */
export const shouldTrim = (totalBytes: number, liveAfterLastTrim: number) =>
  totalBytes >= MIN_HEAP_BYTES && totalBytes >= liveAfterLastTrim * 2;

const loadGc = (): (() => void) | undefined => {
  NodeV8.setFlagsFromString("--expose-gc");
  const gc: unknown = NodeVM.runInNewContext("gc");
  return typeof gc === "function" ? (gc as () => void) : undefined;
};

export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const gc = yield* Effect.sync(loadGc);
    if (gc === undefined) return;
    const liveAfterLastTrim = yield* Ref.make(0);
    const check = Effect.gen(function* () {
      const total = NodeV8.getHeapStatistics().total_heap_size;
      if (!shouldTrim(total, yield* Ref.get(liveAfterLastTrim))) return;
      gc();
      const after = NodeV8.getHeapStatistics();
      yield* Ref.set(liveAfterLastTrim, after.used_heap_size);
      yield* Effect.logDebug("Trimmed the server heap.", {
        beforeMB: Math.round(total / 1048576),
        afterMB: Math.round(after.total_heap_size / 1048576),
      });
    });
    yield* check.pipe(Effect.repeat(Schedule.spaced(CHECK_EVERY)), Effect.forkScoped);
  }),
);
