#!/usr/bin/env node
// Copies the live database (read-only) into a dev home, small and with nothing in it that a server
// would start by itself. ortresd migrates the copy when it starts.
import * as NodeOS from "node:os";
import * as NodeSqlite from "node:sqlite";

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { resolveWorktreeT3Home } from "@ortres/shared/devHome";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";
import { Command, Flag } from "effect/cli";

export class MigrateDevDbError extends Schema.TaggedError<MigrateDevDbError>()(
  "MigrateDevDbError",
  { reason: Schema.String, cause: Schema.optional(Schema.Defect()) },
) {
  override get message(): string {
    return this.reason;
  }
}

export interface MigrateDevDbInput {
  readonly baseDir?: string | undefined;
  readonly source?: string | undefined;
  readonly projects: number;
  readonly threadsPerProject: number;
  /** Test override for the live homes, which this never writes to. */
  readonly liveHomes?: ReadonlyArray<string> | undefined;
}

const PROVIDER_SESSIONS_TABLE = "orchestration_v2_projection_provider_sessions";
const CLEARED_TABLES = [
  "scheduled_tasks",
  "orchestration_v2_effect_outbox",
  "orchestration_v2_thread_launch_workflows",
  "orchestration_command_receipts",
  "provider_session_runtime",
  "auth_sessions",
  "auth_pairing_links",
  "peer_environment_links",
];

const decodeRuntimeState = Schema.decodeEffect(
  Schema.fromJsonString(Schema.Struct({ pid: Schema.Number })),
);

const isProcessAlive = (pid: number): boolean => {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    // EPERM means the process exists but belongs to someone else.
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
};

const ensureNotInUse = Effect.fn("migrateDevDb.ensureNotInUse")(function* (databasePath: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const state = yield* fs
    .readFileString(path.join(path.dirname(databasePath), "server-runtime.json"))
    .pipe(Effect.flatMap(decodeRuntimeState), Effect.option);
  if (Option.isSome(state) && isProcessAlive(state.value.pid)) {
    return yield* new MigrateDevDbError({
      reason: `The dev database at '${databasePath}' is open by a running server (pid ${state.value.pid} per server-runtime.json). Stop that server first; if that pid is not an Ortres server, delete the server-runtime.json next to the database.`,
    });
  }
  if (!(yield* fs.exists(databasePath))) return;
  yield* Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql.unsafe("PRAGMA busy_timeout = 0").unprepared;
    yield* sql.unsafe("BEGIN IMMEDIATE").unprepared;
    yield* sql.unsafe("ROLLBACK").unprepared;
    const [checkpoint] = yield* sql.unsafe<{ busy: number }>("PRAGMA wal_checkpoint(TRUNCATE)")
      .unprepared;
    if (Number(checkpoint?.busy ?? 0) !== 0) return yield* Effect.fail("its WAL is held");
  }).pipe(
    Effect.provide(NodeSqliteClient.layer({ filename: databasePath })),
    Effect.mapError(
      (cause) =>
        new MigrateDevDbError({
          reason: `The dev database at '${databasePath}' is in use. Stop the dev server first; if none is running, delete the -wal and -shm files next to it.`,
          cause,
        }),
    ),
  );
});

const removeDatabaseFiles = Effect.fn("migrateDevDb.removeDatabaseFiles")(function* (file: string) {
  const fs = yield* FileSystem.FileSystem;
  for (const suffix of ["", "-wal", "-shm"]) {
    yield* fs.remove(`${file}${suffix}`, { force: true });
  }
});

/** One step holds one read transaction, so writes of a live server cannot restart the copy. */
const backUp = (source: string, destination: string) =>
  Effect.tryPromise({
    try: async () => {
      const database = new NodeSqlite.DatabaseSync(source, { readOnly: true });
      try {
        await NodeSqlite.backup(database, destination, { rate: 2 ** 31 - 1 });
      } finally {
        database.close();
      }
    },
    catch: (cause) => new MigrateDevDbError({ reason: `Could not copy '${source}'.`, cause }),
  });

/**
 * Threads a server started on this database could continue by itself, which would run paid models.
 * Selects more than startup recovery does: a thread left out of a dev copy costs nothing.
 */
const createResumableThreads = Effect.fn("migrateDevDb.createResumableThreads")(function* () {
  const sql = yield* SqlClient.SqlClient;
  yield* sql`CREATE TEMP TABLE resumable_threads AS
    SELECT thread_id FROM orchestration_v2_projection_runs
    WHERE status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
      OR json_type(payload_json, '$.delegatedCompletion.delivery') = 'object'
    UNION
    SELECT r.thread_id FROM orchestration_v2_projection_runs r
    WHERE r.status = 'failed' AND r.ordinal = (
      SELECT MAX(latest.ordinal) FROM orchestration_v2_projection_runs latest
      WHERE latest.thread_id = r.thread_id)
    UNION
    SELECT thread_id FROM orchestration_v2_projection_threads
    WHERE json_extract(payload_json, '$.limitRecovery') IS NOT NULL
    UNION
    SELECT thread_id FROM orchestration_v2_projection_turn_items
    WHERE status IN ('pending', 'running', 'waiting')
    UNION
    SELECT thread_id FROM orchestration_v2_projection_provider_threads
    WHERE status = 'active' OR json_array_length(payload_json, '$.pendingBackgroundTasks') > 0
    UNION
    SELECT thread_id FROM orchestration_v2_projection_runtime_requests WHERE status = 'pending'
    UNION
    SELECT thread_id FROM ${sql(PROVIDER_SESSIONS_TABLE)}
    WHERE status <> 'stopped' AND thread_id IS NOT NULL
    UNION
    SELECT bindings.thread_id FROM orchestration_v2_projection_provider_session_bindings bindings
    JOIN ${sql(PROVIDER_SESSIONS_TABLE)} sessions
      ON sessions.provider_session_id = bindings.provider_session_id
    WHERE sessions.status <> 'stopped'
    UNION
    SELECT child.thread_id FROM orchestration_v2_projection_threads child
    WHERE json_extract(child.payload_json, '$.lineage.relationshipToParent') = 'subagent'
      AND json_extract(child.payload_json, '$.forkedFrom.type') = 'node'
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_context_transfers transfer
        WHERE transfer.source_thread_id = child.thread_id
          AND transfer.target_thread_id = json_extract(child.payload_json, '$.lineage.parentThreadId')
          AND transfer.type = 'subagent_result')`;
});

/** Keeps recent projects with their recent threads. A family of forks and subagents stays whole. */
const prune = Effect.fn("migrateDevDb.prune")(function* (input: MigrateDevDbInput) {
  const sql = yield* SqlClient.SqlClient;
  const tables = new Set(
    (yield* sql<{ name: string }>`SELECT name FROM sqlite_master WHERE type = 'table'`).map(
      (table) => table.name,
    ),
  );
  if (tables.has("projection_threads")) {
    const [pending] = yield* sql<{ count: number }>`
      SELECT COUNT(*) AS count FROM projection_threads WHERE thread_id NOT IN (
        SELECT thread_id FROM orchestration_v2_projection_threads)`;
    if (Number(pending?.count ?? 0) > 0) {
      return yield* new MigrateDevDbError({
        reason: `The source holds ${pending!.count} legacy threads no server has imported yet. Start a server once on a home with a copy of it, then pass the userdata/statev2.sqlite that server leaves behind as --source.`,
      });
    }
  }
  yield* createResumableThreads();
  yield* sql`CREATE TEMP TABLE thread_families AS
    SELECT thread_id, updated_at,
      COALESCE(json_extract(payload_json, '$.lineage.rootThreadId'), thread_id) AS root_id
    FROM orchestration_v2_projection_threads`;
  yield* sql`CREATE TEMP TABLE stopped_families AS
    SELECT f.root_id, root.project_id, MAX(f.updated_at) AS updated_at, COUNT(*) AS size
    FROM thread_families f
    JOIN orchestration_v2_projection_threads root ON root.thread_id = f.root_id
    WHERE root.deleted_at IS NULL
      AND json_extract(root.payload_json, '$.deletedAt') IS NULL
      AND json_extract(root.payload_json, '$.archivedAt') IS NULL
    GROUP BY f.root_id, root.project_id
    HAVING SUM(f.thread_id IN (SELECT thread_id FROM resumable_threads)) = 0`;
  yield* sql`CREATE TEMP TABLE kept_projects AS
    SELECT p.project_id FROM projection_projects p
    LEFT JOIN (
      SELECT project_id, MAX(updated_at) AS last_stopped_at FROM stopped_families GROUP BY project_id
    ) q ON q.project_id = p.project_id
    WHERE p.deleted_at IS NULL
    ORDER BY (q.last_stopped_at IS NULL) ASC, COALESCE(q.last_stopped_at, p.updated_at) DESC
    LIMIT ${input.projects}`;
  yield* sql`CREATE TEMP TABLE kept_threads AS
    SELECT f.thread_id FROM thread_families f WHERE f.root_id IN (
      SELECT root_id FROM (
        SELECT sf.root_id, ROW_NUMBER() OVER (
          PARTITION BY sf.project_id ORDER BY sf.updated_at DESC) AS recency_rank
        FROM stopped_families sf JOIN kept_projects kp ON kp.project_id = sf.project_id
        -- One orchestrator family can hold hundreds of subagents and most of the database.
        WHERE sf.size <= ${input.threadsPerProject})
      WHERE recency_rank <= ${input.threadsPerProject})`;

  // A row that points into a cleared table goes with it, however far down the chain.
  const references = yield* sql<{ name: string; parent: string }>`
    SELECT m.name, f."table" AS parent FROM sqlite_master m, pragma_foreign_key_list(m.name) f
    WHERE m.type = 'table'`;
  const cleared = new Set(CLEARED_TABLES);
  for (let grew = true; grew;) {
    grew = false;
    for (const { name, parent } of references) {
      if (!cleared.has(parent) || cleared.has(name)) continue;
      cleared.add(name);
      grew = true;
    }
  }
  const threadTables = yield* sql<{ name: string }>`
    SELECT m.name FROM sqlite_master m, pragma_table_info(m.name) c
    WHERE m.type = 'table' AND c.name = 'thread_id' AND m.name <> ${PROVIDER_SESSIONS_TABLE}`;

  yield* sql.withTransaction(
    Effect.gen(function* () {
      yield* sql.unsafe("PRAGMA defer_foreign_keys = ON").unprepared;
      for (const table of cleared) {
        if (tables.has(table)) yield* sql`DELETE FROM ${sql(table)}`;
      }
      yield* sql`DELETE FROM projection_projects
        WHERE project_id NOT IN (SELECT project_id FROM kept_projects)`;
      yield* sql`DELETE FROM ${sql(PROVIDER_SESSIONS_TABLE)}
        WHERE COALESCE(thread_id, '') NOT IN (SELECT thread_id FROM kept_threads)
          AND provider_session_id NOT IN (
            SELECT provider_session_id FROM orchestration_v2_projection_provider_session_bindings
            WHERE thread_id IN (SELECT thread_id FROM kept_threads))`;
      for (const { name } of threadTables) {
        yield* sql`DELETE FROM ${sql(name)}
          WHERE thread_id NOT IN (SELECT thread_id FROM kept_threads)`;
      }
      yield* sql`DELETE FROM orchestration_v2_projection_context_transfers
        WHERE source_thread_id NOT IN (SELECT thread_id FROM kept_threads)
           OR target_thread_id NOT IN (SELECT thread_id FROM kept_threads)`;
      yield* sql`DELETE FROM orchestration_events
        WHERE (aggregate_kind = 'thread' AND stream_id NOT IN (SELECT thread_id FROM kept_threads))
           OR (aggregate_kind = 'project' AND stream_id NOT IN (SELECT project_id FROM kept_projects))`;
      yield* sql`UPDATE orchestration_v2_projection_threads
        SET payload_json = json_set(payload_json, '$.pullRequests', json((
          SELECT json_group_array(json_remove(link.value, '$.watch') ORDER BY link.key)
          FROM json_each(payload_json, '$.pullRequests') AS link)))
        WHERE EXISTS (
          SELECT 1 FROM json_each(payload_json, '$.pullRequests') AS link
          WHERE json_extract(link.value, '$.watch') IS NOT NULL)`;
      // Copied threads keep their real worktree paths, where a settle script would run.
      yield* sql`UPDATE projection_projects
        SET scripts_json = (
          SELECT json_group_array(json_remove(script.value, '$.runOnSettle') ORDER BY script.key)
          FROM json_each(scripts_json) AS script)
        WHERE EXISTS (
          SELECT 1 FROM json_each(scripts_json) AS script
          WHERE json_extract(script.value, '$.runOnSettle') IS NOT NULL)`;
    }),
  );
  return yield* sql<{ title: string; threads: number }>`
    SELECT p.title, (SELECT COUNT(*) FROM orchestration_v2_projection_threads t
      WHERE t.project_id = p.project_id) AS threads
    FROM projection_projects p ORDER BY p.updated_at DESC`;
});

export const migrateDevDb = Effect.fn("migrateDevDb")(function* (input: MigrateDevDbInput) {
  // A negative LIMIT means unlimited in SQLite.
  if (input.projects < 1 || input.threadsPerProject < 0) {
    return yield* new MigrateDevDbError({
      reason: "--projects must be at least 1 and --threads-per-project at least 0.",
    });
  }
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const liveHomes =
    input.liveHomes ?? [".ortres", ".t3"].map((folder) => path.join(NodeOS.homedir(), folder));
  const baseDir =
    input.baseDir !== undefined
      ? path.resolve(input.baseDir)
      : yield* resolveWorktreeT3Home(yield* HostProcess.WorkingDirectory);
  if (baseDir === undefined) {
    return yield* new MigrateDevDbError({
      reason: "Not inside a linked git worktree. Pass --base-dir to target an isolated .t3 folder.",
    });
  }
  let source = input.source === undefined ? undefined : path.resolve(input.source);
  if (source === undefined) {
    const candidates = liveHomes.map((home) => path.join(home, "userdata/statev2.sqlite"));
    source = candidates[0]!;
    for (const candidate of candidates.toReversed()) {
      if (yield* fs.exists(candidate)) source = candidate;
    }
  }
  if (!(yield* fs.exists(source))) {
    return yield* new MigrateDevDbError({ reason: `There is no source database at '${source}'.` });
  }

  const stateDir = path.join(baseDir, "userdata");
  yield* fs.makeDirectory(baseDir, { recursive: true });
  // A link or another letter case can name a live home, so compare where the paths lead.
  const real = (file: string) =>
    fs.realPath(file).pipe(
      Effect.orElseSucceed(() => file),
      Effect.map((resolved) => path.resolve(resolved).toLowerCase()),
    );
  const targets = [yield* real(baseDir), yield* real(stateDir)];
  for (const home of liveHomes) {
    const live = [yield* real(home), yield* real(path.join(home, "userdata"))];
    if (targets.some((target) => live.includes(target))) {
      return yield* new MigrateDevDbError({
        reason: "Refusing to replace the live Ortres database. Use an isolated --base-dir.",
      });
    }
  }
  yield* fs.makeDirectory(stateDir, { recursive: true });
  const databasePath = path.join(stateDir, "statev2.sqlite");
  const snapshotPath = `${databasePath}.migrate-dev-db-tmp`;
  for (const rewritten of [databasePath, snapshotPath]) {
    if ((yield* real(rewritten)) === (yield* real(source))) {
      return yield* new MigrateDevDbError({
        reason: `'${source}' is a file this command replaces. Pick another --source or --base-dir.`,
      });
    }
  }

  yield* ensureNotInUse(databasePath);
  yield* removeDatabaseFiles(snapshotPath);
  const projects = yield* Effect.gen(function* () {
    yield* Console.log(`Copying ${source} (read-only)...`);
    yield* backUp(source, snapshotPath);
    yield* Console.log(
      `Pruning to ${input.projects} projects, ${input.threadsPerProject} stopped threads each...`,
    );
    return yield* Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      const kept = yield* prune(input);
      // A server may have started meanwhile.
      yield* ensureNotInUse(databasePath);
      yield* removeDatabaseFiles(databasePath);
      yield* sql`VACUUM INTO ${databasePath}`;
      return kept;
    }).pipe(
      Effect.provide(NodeSqliteClient.layer({ filename: snapshotPath })),
      Effect.catchTags({
        SqlError: (cause) =>
          Effect.fail(
            new MigrateDevDbError({
              reason: `Could not prune the copy of '${source}'. If an older version wrote it, start this version once on a home with a copy of it and pass that database as --source.`,
              cause,
            }),
          ),
      }),
    );
  }).pipe(Effect.ensuring(removeDatabaseFiles(snapshotPath).pipe(Effect.ignore)));
  yield* fs.chmod(databasePath, 0o600);
  return { databasePath, projects, sizeBytes: Number((yield* fs.stat(databasePath)).size) };
});

export const migrateDevDbCommand = Command.make(
  "migrate-dev-db",
  {
    projects: Flag.Int("projects").pipe(
      Flag.withDefault(5),
      Flag.withDescription("How many recently updated projects to keep."),
    ),
    threadsPerProject: Flag.Int("threads-per-project").pipe(
      Flag.withDefault(10),
      Flag.withDescription(
        "How many recent stopped threads, with their forks and subagents, to keep per project. A family with more threads than this is skipped.",
      ),
    ),
    baseDir: Flag.String("base-dir").pipe(
      Flag.optional,
      Flag.map(Option.getOrUndefined),
      Flag.withDescription("Isolated .t3 directory. Defaults to the current worktree's .t3."),
    ),
    source: Flag.String("source").pipe(
      Flag.optional,
      Flag.map(Option.getOrUndefined),
      Flag.withDescription(
        "Source database. Defaults to ~/.ortres/userdata/statev2.sqlite, falling back to the legacy ~/.t3/userdata/statev2.sqlite.",
      ),
    ),
  },
  (input) =>
    Effect.gen(function* () {
      const result = yield* migrateDevDb(input);
      yield* Console.log(
        `Dev database ready: ${result.databasePath} (${(result.sizeBytes / 1024 ** 2).toFixed(1)} MB)`,
      );
      for (const project of result.projects) {
        yield* Console.log(`  ${project.title}: ${project.threads} threads`);
      }
      yield* Console.log("The server migrates it when it starts.");
    }),
).pipe(
  Command.withDescription("Rebuild the dev database from a pruned copy of the live one."),
);

if (import.meta.main) {
  Command.run(migrateDevDbCommand, { version: "0.0.0" }).pipe(
    Effect.provide(NodeServices.layer),
    NodeRuntime.runMain,
  );
}
