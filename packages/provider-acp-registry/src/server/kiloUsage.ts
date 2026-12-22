import { expandHomePath } from "@ortres/provider-core/server/pathExpansion";
import {
  totalTokens,
  type ProviderUsageReader,
  type UsageRecord,
} from "@ortres/provider-core/server/usage";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import type * as PlatformError from "effect/PlatformError";
import * as Semaphore from "effect/Semaphore";
import * as SqlClient from "effect/sql/SqlClient";

import { isKiloAcpAgent, type AcpRegistrySettings } from "../settings.ts";

function object(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function tokens(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.trunc(value) : 0;
}

function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

const FREE_MODEL_PATTERN = /(?:[:/_-]free)$/i;

/**
 * One Kilo Code CLI assistant message, as stored in the `message` table of kilo.db.
 * Kilo is a fork of OpenCode, so tokens and timing have the same shape, and it records
 * zero cost for every model (including paid gateway models), so only free models report zero.
 */
export function parseKiloMessage(
  source: string,
  fallback: {
    readonly id?: string;
    readonly sessionId?: string;
    readonly timestampMs?: number;
  } = {},
): UsageRecord | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(source);
  } catch {
    return null;
  }
  const message = object(parsed);
  if (message.role !== undefined && message.role !== "assistant") return null;
  const usage = object(message.tokens);
  const cache = object(usage.cache);
  const modelReference = object(message.model);
  const model = text(message.modelID) || text(modelReference.id) || text(modelReference.modelID);
  const timestampMs = object(message.time).created ?? fallback.timestampMs;
  if (!model || typeof timestampMs !== "number" || !Number.isFinite(timestampMs)) return null;
  const reasoningTokens = tokens(usage.reasoning);
  const totals = {
    uncachedInputTokens: tokens(usage.input),
    cachedInputTokens: tokens(cache.read),
    cacheCreationTokens: tokens(cache.write),
    outputTokens: tokens(usage.output) + reasoningTokens,
    reasoningTokens,
  };
  if (totalTokens(totals) === 0) return null;
  const cost = message.cost;
  const free = FREE_MODEL_PATTERN.test(model);
  const id = fallback.id || text(message.id);
  return {
    provider: "kilo",
    timestampMs,
    model,
    sessionId: fallback.sessionId || text(message.sessionID),
    totals,
    reportedCostUsd:
      typeof cost === "number" && Number.isFinite(cost) && (cost > 0 || (free && cost === 0))
        ? cost
        : null,
    speed: "standard",
    dedupeKey: id ? `kilo:${id}` : null,
  };
}

export interface KiloUsageReadResult {
  readonly files: readonly { readonly path: string; readonly records: readonly UsageRecord[] }[];
  readonly missing: boolean;
  readonly error: boolean;
}

const isNotFound = (cause: PlatformError.PlatformError) => cause.reason._tag === "NotFound";
const MESSAGE_BATCH_SIZE = 512;

const isSymbolicLink = Effect.fnUntraced(function* (path: string) {
  const fileSystem = yield* FileSystem.FileSystem;
  return yield* Effect.isSuccess(fileSystem.readLink(path));
});

const entryInfo = Effect.fn("kiloUsage.entryInfo")(function* (path: string) {
  const fileSystem = yield* FileSystem.FileSystem;
  if (yield* isSymbolicLink(path)) {
    return { type: "SymbolicLink" as const, mtime: Option.none<Date>() };
  }
  return yield* fileSystem.stat(path);
});

// Concurrent scans of the same database would each read every message.
const scanLock = Semaphore.makeUnsafe(1);

export const readKiloUsage = Effect.fn("readKiloUsage")(function* (
  root: string,
  sinceMs: number,
): Effect.fn.Return<KiloUsageReadResult, never, FileSystem.FileSystem | Path.Path> {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const files: { path: string; records: UsageRecord[] }[] = [];
  const seen = new Set<string>();
  let found = false;
  let error = false;
  const append = (records: UsageRecord[], record: UsageRecord | null) => {
    if (record === null || record.timestampMs < sinceMs) return;
    if (record.dedupeKey !== null) {
      if (seen.has(record.dedupeKey)) return;
      seen.add(record.dedupeKey);
    }
    records.push(record);
  };

  const databases = yield* fileSystem.readDirectory(root).pipe(
    Effect.flatMap((names) =>
      Effect.filter(
        names.filter((name) => /^kilo(?:-[a-zA-Z0-9_-]+)?\.db$/.test(name)),
        (name) =>
          entryInfo(path.join(root, name)).pipe(
            Effect.map((info) => info.type === "File"),
            Effect.catchTags({
              PlatformError: (cause) =>
                isNotFound(cause) ? Effect.succeed(false) : Effect.fail(cause),
            }),
          ),
      ),
    ),
    Effect.map((names) =>
      names.sort((a, b) => (a === "kilo.db" ? -1 : b === "kilo.db" ? 1 : a.localeCompare(b))),
    ),
    Effect.catchTags({
      PlatformError: (cause) => {
        if (!isNotFound(cause)) error = true;
        return Effect.succeed([]);
      },
    }),
  );

  for (const name of databases) {
    found = true;
    const file = { path: path.join(root, name), records: [] as UsageRecord[] };
    files.push(file);
    yield* Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      // Fail promptly on live-writer locks instead of stalling the server.
      yield* sql.unsafe("PRAGMA busy_timeout = 100");
      const tables = new Set(
        (yield* sql.unsafe<{ readonly name: unknown }>(
          "SELECT name FROM sqlite_master WHERE type = 'table'",
        )).map((row) => row.name),
      );
      if (!tables.has("message")) {
        error = true;
        return;
      }
      // Project only the fields usage needs: message bodies can be hundreds of MB.
      const rows = yield* sql.unsafe<{
        readonly id: unknown;
        readonly session_id: unknown;
        readonly created: unknown;
        readonly data: unknown;
      }>(
        `SELECT id, session_id, time_created AS created, json_object(
           'tokens', data -> '$.tokens', 'cost', data -> '$.cost',
           'modelID', data -> '$.modelID', 'providerID', data -> '$.providerID',
           'time', data -> '$.time'
         ) AS data
         FROM message
         WHERE time_created >= ? AND json_valid(data)
           AND json_extract(data, '$.role') = 'assistant'
         ORDER BY time_created`,
        [sinceMs],
      );
      for (let start = 0; start < rows.length; start += MESSAGE_BATCH_SIZE) {
        for (const row of rows.slice(start, start + MESSAGE_BATCH_SIZE)) {
          append(
            file.records,
            parseKiloMessage(text(row.data), {
              id: text(row.id),
              sessionId: text(row.session_id),
              ...(typeof row.created === "number" ? { timestampMs: row.created } : {}),
            }),
          );
        }
        yield* Effect.yieldNow;
      }
    }).pipe(
      (read) => Effect.flatMap(SqlClient.SqlClient, (sql) => sql.withTransaction(read)),
      // Run the scan on a reader worker so large databases do not block the server's event loop.
      NodeSqliteClient.readOnly,
      Effect.provide(
        NodeSqliteClient.layer({ filename: file.path, readonly: true, readerWorker: true }),
      ),
      Effect.catchTags({
        SqlError: () => {
          error = true;
          return Effect.void;
        },
      }),
    );
  }

  return { files, missing: !found && !error, error };
}, scanLock.withPermit);

const resolveKiloDataDirs = Effect.fn("resolveKiloDataDirs")(function* (
  environment: NodeJS.ProcessEnv,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const homeDirectory = yield* HostProcess.HomeDirectory;
  const roots = environment["KILO_DATA_DIR"]
    ?.split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  const dataHome = environment["XDG_DATA_HOME"]?.trim();
  const defaults = [
    path.join(
      dataHome && path.isAbsolute(dataHome)
        ? dataHome
        : path.join(homeDirectory, ".local", "share"),
      "kilo",
    ),
  ];
  const canonical = new Set<string>();
  for (const root of roots?.length ? roots : defaults) {
    const resolved = path.resolve(expandHomePath(root, homeDirectory));
    canonical.add(yield* fileSystem.realPath(resolved).pipe(Effect.orElseSucceed(() => resolved)));
  }
  return [...canonical];
});

export type KiloUsageReaderEnv = FileSystem.FileSystem | Path.Path;

export const kiloUsageReader: ProviderUsageReader<AcpRegistrySettings, KiloUsageReaderEnv> = {
  kind: "scan",
  provider: "kilo",
  readsInstance: isKiloAcpAgent,
  scan: Effect.fn("kiloUsageReader.scan")(function* ({ instances, windowStartMs }) {
    const roots = new Set<string>();
    for (const instance of instances) {
      for (const root of yield* resolveKiloDataDirs(instance.environment)) roots.add(root);
    }
    return yield* Effect.forEach(
      roots,
      (dir) =>
        readKiloUsage(dir, windowStartMs).pipe(
          Effect.map((result) => ({
            dir,
            files: result.missing && !result.error ? null : result.files,
            status: result.error ? ("partial" as const) : ("ok" as const),
            ...(result.error ? { message: "Some Kilo Code history could not be read." } : {}),
          })),
        ),
      { concurrency: "unbounded" },
    );
  }),
};
