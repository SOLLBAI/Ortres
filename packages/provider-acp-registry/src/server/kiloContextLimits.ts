import { collectUint8StreamText } from "@ortres/provider-core/server/collectStreamText";
import { writeFileStringAtomically } from "@ortres/shared/atomicWrite";
import { resolveSpawnCommand } from "@ortres/shared/shell";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as ChildProcess from "effect/process/ChildProcess";
import * as ChildProcessSpawner from "effect/process/ChildProcessSpawner";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import type * as AcpSessionRuntime from "@ortres/provider-acp/server/AcpSessionRuntime";

/**
 * Kilo merges this JSON over its own config files (`kilo.jsonc`), deeper keys winning, so Ortres
 * can fill in what a user's config leaves out without writing to it.
 */
export const KILO_CONFIG_CONTENT_ENV = "KILO_CONFIG_CONTENT";

/**
 * Kilo compacts a session on its own only for a model whose context window it knows. A model a
 * user adds to `kilo.jsonc` without `limit.context` never compacts: its session grows until the
 * provider refuses it. Such a model gets this window until a refusal names the real one.
 */
export const KILO_DEFAULT_CONTEXT_TOKENS = 128_000;
/** The reply budget Kilo asks for by default, kept for models it gets a limit from Ortres. */
export const KILO_DEFAULT_OUTPUT_TOKENS = 32_000;

const MAX_LISTING_BYTES = 32 * 1024 * 1024;
const LISTING_TIMEOUT = "30 seconds";

const CONTEXT_WINDOW_PATTERNS: ReadonlyArray<RegExp> = [
  // "exceeds the model's context window of 1048576 tokens"
  /context window (?:of|is) ([\d,]+) tokens/i,
  // "This model's maximum context length is 131072 tokens"
  /maximum context length (?:is|of) ([\d,]+) tokens/i,
  // "prompt is too long: 210000 tokens > 200000 maximum"
  /tokens > ([\d,]+) maximum/i,
];

/** The context window a provider's refusal names, in tokens. */
export function contextWindowFromError(message: string): number | undefined {
  for (const pattern of CONTEXT_WINDOW_PATTERNS) {
    const match = pattern.exec(message);
    const value = match?.[1] === undefined ? Number.NaN : Number(match[1].replaceAll(",", ""));
    if (Number.isSafeInteger(value) && value >= 1024) return value;
  }
  return undefined;
}

/** The text of an ACP prompt failure, wherever the agent put it. */
export function promptErrorText(error: unknown): string {
  if (typeof error === "string") return error;
  if (typeof error !== "object" || error === null) return "";
  const record = error as Record<string, unknown>;
  const data =
    typeof record.data === "object" && record.data !== null
      ? (record.data as Record<string, unknown>)
      : {};
  return [record.errorMessage, record.message, data.details, data.message]
    .filter((part): part is string => typeof part === "string")
    .join("\n");
}

/** `provider/model`, the id Kilo lists a model by and ACP selects it with. */
export type KiloModelKey = string;

/**
 * The models `kilo models --verbose` lists without a context window. Each model is a
 * `provider/model` line followed by its JSON, which closes with a `}` line of its own.
 */
export function kiloModelsWithoutContextLimit(listing: string): ReadonlyArray<KiloModelKey> {
  const lines = listing.split(/\r?\n/);
  const missing: KiloModelKey[] = [];
  for (let index = 0; index < lines.length; index += 1) {
    const key = lines[index]?.trim() ?? "";
    if (lines[index + 1] !== "{" || !/^[^\s/]+\/\S+$/.test(key)) continue;
    const end = lines.indexOf("}", index + 1);
    if (end === -1) break;
    const json = lines.slice(index + 1, end + 1).join("\n");
    index = end;
    try {
      const model = JSON.parse(json) as { readonly limit?: { readonly context?: unknown } };
      const context = model.limit?.context;
      if (typeof context !== "number" || context <= 0) missing.push(key);
    } catch {
      // A model Ortres cannot read keeps whatever Kilo knows of it.
    }
  }
  return missing;
}

function splitModelKey(key: KiloModelKey): readonly [string, string] | undefined {
  const slash = key.indexOf("/");
  if (slash <= 0 || slash === key.length - 1) return undefined;
  return [key.slice(0, slash), key.slice(slash + 1)];
}

/**
 * The config Ortres hands Kilo: a context window for every model without one, and the window a
 * provider refusal named for a model, which wins over a guess and over a window Kilo had wrong.
 */
export function kiloLimitsConfig(input: {
  readonly withoutLimit: ReadonlyArray<KiloModelKey>;
  readonly learned: Readonly<Record<KiloModelKey, number>>;
}): string | undefined {
  const providers: Record<string, { models: Record<string, unknown> }> = {};
  const add = (key: KiloModelKey, context: number) => {
    const parts = splitModelKey(key);
    if (parts === undefined) return;
    const [providerId, modelId] = parts;
    const provider = (providers[providerId] ??= { models: {} });
    provider.models[modelId] = {
      limit: {
        context,
        // A reply must leave room for some input.
        output: Math.min(KILO_DEFAULT_OUTPUT_TOKENS, Math.floor(context / 4)),
      },
    };
  };
  for (const key of input.withoutLimit) add(key, KILO_DEFAULT_CONTEXT_TOKENS);
  for (const [key, context] of Object.entries(input.learned)) add(key, context);
  return Object.keys(providers).length === 0 ? undefined : JSON.stringify({ provider: providers });
}

/** `kilo acp` with `models --verbose` in place of `acp`, or undefined for another command line. */
export function kiloModelListingArgs(
  args: ReadonlyArray<string>,
): ReadonlyArray<string> | undefined {
  const acp = args.lastIndexOf("acp");
  if (acp === -1) return undefined;
  return [...args.slice(0, acp), "models", "--verbose", ...args.slice(acp + 1)];
}

const StoredLimits = Schema.fromJsonString(
  Schema.Struct({ models: Schema.Record(Schema.String, Schema.Number) }),
);
const decodeStored = Schema.decodeUnknownEffect(StoredLimits);
const encodeStored = Schema.encodeEffect(StoredLimits);

const readListing = Effect.fn("KiloContextLimits.readListing")(function* (
  spawn: AcpSessionRuntime.AcpSpawnInput,
) {
  const args = kiloModelListingArgs(spawn.args);
  if (args === undefined) return undefined;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const resolved = yield* resolveSpawnCommand(
    spawn.command,
    args,
    spawn.env === undefined ? {} : { env: spawn.env },
  );
  const child = yield* spawner.spawn(
    ChildProcess.make(resolved.command, resolved.args, {
      ...(spawn.cwd === undefined ? {} : { cwd: spawn.cwd }),
      ...(spawn.env === undefined ? {} : { env: spawn.env }),
      shell: resolved.shell,
    }),
  );
  yield* Effect.addFinalizer(() => child.kill().pipe(Effect.ignore));
  const [stdout, exitCode] = yield* Effect.all(
    [
      collectUint8StreamText({ stream: child.stdout, maxBytes: MAX_LISTING_BYTES }),
      Stream.runDrain(child.stderr).pipe(Effect.andThen(child.exitCode)),
    ],
    { concurrency: "unbounded" },
  );
  return Number(exitCode) === 0 && !stdout.truncated ? stdout.text : undefined;
});

/**
 * Context windows for Kilo, kept per provider instance: the models it lists without one, read
 * once per process, and the windows provider refusals named, kept on disk.
 */
export const makeKiloContextLimits = Effect.fn("makeKiloContextLimits")(function* (input: {
  readonly cacheDir: string;
  readonly instanceId: string;
}) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const id = input.instanceId.replace(/[^A-Za-z0-9._-]/g, "_");
  const filePath = path.join(input.cacheDir, `kilo-context-limits-${id}.json`);
  const stored = yield* fs.readFileString(filePath).pipe(
    Effect.flatMap(decodeStored),
    Effect.orElseSucceed(() => ({ models: {} as Record<string, number> })),
  );
  const learned: Record<KiloModelKey, number> = { ...stored.models };
  let unsaved = false;
  let revision = 0;
  let withoutLimit: ReadonlyArray<KiloModelKey> | undefined;

  const persist = Effect.gen(function* () {
    if (!unsaved) return;
    unsaved = false;
    const text = yield* encodeStored({ models: { ...learned } });
    yield* fs.makeDirectory(input.cacheDir, { recursive: true });
    yield* writeFileStringAtomically({ filePath, contents: text });
  }).pipe(
    Effect.provideService(FileSystem.FileSystem, fs),
    Effect.provideService(Path.Path, path),
    Effect.ignore,
  );

  return {
    /** Changes with every window learned, so an idle shared server restarts with it. */
    key: Effect.sync(() => String(revision)),
    /**
     * Records the window a provider refusal named for `model`. True when it is news, so the
     * next Kilo process gets it.
     */
    learn: (model: KiloModelKey, context: number): boolean => {
      if (splitModelKey(model) === undefined || learned[model] === context) return false;
      learned[model] = context;
      unsaved = true;
      revision += 1;
      return true;
    },
    /** The environment a new Kilo process starts with; empty when the user set the variable. */
    environmentFor: Effect.fn("KiloContextLimits.environmentFor")(function* (
      spawn: AcpSessionRuntime.AcpSpawnInput,
    ): Effect.fn.Return<Record<string, string>, never, ChildProcessSpawner.ChildProcessSpawner> {
      yield* persist;
      if (spawn.env?.[KILO_CONFIG_CONTENT_ENV] !== undefined) return {};
      if (withoutLimit === undefined) {
        const listing = yield* readListing(spawn).pipe(
          Effect.scoped,
          Effect.timeoutOption(LISTING_TIMEOUT),
          Effect.map((result) => (result._tag === "Some" ? result.value : undefined)),
          Effect.orElseSucceed(() => undefined),
        );
        if (listing !== undefined) withoutLimit = kiloModelsWithoutContextLimit(listing);
      }
      const content = kiloLimitsConfig({ withoutLimit: withoutLimit ?? [], learned });
      const environment: Record<string, string> = {};
      if (content !== undefined) environment[KILO_CONFIG_CONTENT_ENV] = content;
      return environment;
    }),
  };
});

export type KiloContextLimits = Effect.Success<ReturnType<typeof makeKiloContextLimits>>;
