// Loading a definition file: its code is handed the API as globals and says what it defines.
import * as NodeAsyncHooks from "node:async_hooks";
// @effect-diagnostics-next-line nodeBuiltinImport:off -- the CommonJS cache is cleared in the same tick as the import.
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeURL from "node:url";

import * as Effect from "effect/Effect";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";

import type { WorkflowDefinition } from "./workflow.ts";

export class WorkflowDefinitionsLoadError extends Schema.TaggedError<WorkflowDefinitionsLoadError>()(
  "WorkflowDefinitionsLoadError",
  { module: Schema.String, cause: Schema.Defect() },
) {
  override get message(): string {
    return `Could not load workflow definitions from ${this.module}.`;
  }
}

const isDefinition = (value: unknown): value is WorkflowDefinition =>
  typeof value === "object" &&
  value !== null &&
  typeof (value as WorkflowDefinition).name === "string" &&
  typeof (value as WorkflowDefinition).version === "number" &&
  typeof (value as WorkflowDefinition).body === "function" &&
  // The engine walks these at start, and a file can export an object that only looks like one.
  Array.isArray((value as WorkflowDefinition).triggers) &&
  Array.isArray((value as WorkflowDefinition).resumeAfter) &&
  typeof (value as WorkflowDefinition).asks === "object" &&
  (value as WorkflowDefinition).asks !== null;

// The API is handed to a file as globals, which the whole process shares, so files load one at
// a time. A load that was given up on still runs, so `T3.workflow` registers with the load whose
// code calls it, and with none once that load is over.
const loading = Semaphore.makeUnsafe(1);
// A file whose top-level code never settles would otherwise hold every later load. Real time,
// since importing a module is.
const LOAD_DEADLINE_MS = 20_000;

interface Evaluation {
  readonly registered: Array<unknown>;
  open: boolean;
}
const evaluating = new NodeAsyncHooks.AsyncLocalStorage<Evaluation>();
const required = NodeModule.createRequire(import.meta.url);

/** A file with no `import` or `export` loads as CommonJS, which Node keeps by path, not address. */
const forget = (file: string) => {
  delete required.cache[file];
  try {
    delete required.cache[NodeFS.realpathSync(file)];
  } catch {
    // Gone already, so nothing can be kept under its real path either.
  }
};

const within = <A>(work: Promise<A>, ms: number): Promise<A | undefined> => {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<undefined>((resolve) => {
    // @effect-diagnostics-next-line globalTimers:off -- an import runs on real time, not a test clock.
    timer = setTimeout(resolve, ms, undefined);
  });
  return Promise.race([work, late]).finally(() => clearTimeout(timer));
};

const evaluate = async (url: string, evaluation: Evaluation): Promise<ReadonlyArray<unknown>> => {
  const api = await import("./api.ts");
  const { Duration, Effect: effect, Option: option, Schedule, Schema: schema, ...t3 } = api;
  const workflow = ((...input: Parameters<typeof api.workflow>) => {
    const current = evaluating.getStore();
    if (current === undefined || !current.open) {
      throw new Error(
        "T3.workflow was called after its file finished loading. Call it at the top of the file.",
      );
    }
    const definition = api.workflow(...input);
    current.registered.push(definition);
    return definition;
  }) as typeof api.workflow;
  Object.assign(globalThis, {
    T3: { ...t3, workflow },
    Effect: effect,
    Schema: schema,
    Option: option,
    Duration,
    Schedule,
  });
  const loaded = (await evaluating.run(evaluation, () => import(url))) as {
    readonly default?: unknown;
    "module.exports"?: unknown;
  };
  // A file with no `import` or `export` loads as CommonJS, whose default is its `module.exports`:
  // an empty object unless the file set one, which says nothing about what it defines.
  const commonJs = "module.exports" in loaded;
  const exported =
    commonJs &&
    typeof loaded.default === "object" &&
    loaded.default !== null &&
    !Array.isArray(loaded.default) &&
    Object.keys(loaded.default).length === 0
      ? undefined
      : loaded.default;
  // One workflow exported by itself is as good as a list of one.
  const listed =
    exported === undefined
      ? []
      : Array.isArray(exported)
        ? exported
        : isDefinition(exported)
          ? [exported]
          : undefined;
  if (listed === undefined) {
    throw new Error(
      "The default export is not a workflow or a list of them. Call T3.workflow(…), or export what it returned.",
    );
  }
  return [...new Set([...evaluation.registered, ...listed])];
};

/**
 * The workflows a file defines: every `T3.workflow(…)` it calls, and any list it exports.
 * `load` tells one loading of a file from the next: Node keeps a module by its address, so the
 * same address would give back the file as it was the first time.
 */
export const loadDefinitions = Effect.fn("WorkflowRuntime.loadDefinitions")(function* (
  module: string,
  load = 0,
  deadlineMs = LOAD_DEADLINE_MS,
) {
  const path = yield* Path.Path;
  const file = path.resolve(module);
  const url = NodeURL.pathToFileURL(file).href + (load === 0 ? "" : `?${load}`);
  const definitions = yield* Effect.tryPromise({
    try: () => {
      const evaluation: Evaluation = { registered: [], open: true };
      forget(file);
      return within(evaluate(url, evaluation), deadlineMs).finally(() => {
        evaluation.open = false;
        forget(file);
      });
    },
    catch: (cause) => new WorkflowDefinitionsLoadError({ module, cause }),
  }).pipe(loading.withPermits(1));
  if (definitions === undefined) {
    return yield* new WorkflowDefinitionsLoadError({
      module,
      cause: `It did not finish loading within ${deadlineMs / 1000} seconds. Something at the top of the file waits for good.`,
    });
  }
  if (!definitions.every(isDefinition)) {
    return yield* new WorkflowDefinitionsLoadError({
      module,
      cause: "Something it exports is not a workflow. Export only what `T3.workflow` returned.",
    });
  }
  return definitions;
});
