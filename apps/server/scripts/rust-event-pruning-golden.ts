// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records which made-up rows the real database maintenance deletes, for ortresd.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";

import * as ProjectionMaintenance from "../src/orchestration-v2/ProjectionMaintenance.ts";
import * as DatabaseMaintenance from "../src/persistence/DatabaseMaintenance.ts";
import { runMigrations } from "../src/persistence/Migrations.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-event-pruning-golden.ts <output.json>");
const output = NodePath.resolve(target);

// `<25h>` in a statement stands for the time 25 hours before the run.
const timed = (sql: string) =>
  sql.replace(/<(\d+)h>/g, (_, hours) =>
    new Date(Date.now() - Number(hours) * 3_600_000).toISOString(),
  );

const EVENTS = `INSERT INTO orchestration_events (
  event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind,
  payload_json, metadata_json, application_event_version
)`;
const event = (
  stream: string,
  type: string,
  payload: Record<string, unknown> = {},
  { version = 2, kind = "thread" } = {},
) => ({ stream, type, payload, version, kind });
type Event = ReturnType<typeof event>;
const insertEvents = (events: ReadonlyArray<Event>) => {
  const versions = new Map<string, number>();
  const rows = events.map(({ stream, type, payload, version, kind }, index) => {
    const next = (versions.get(`${kind}:${stream}`) ?? 0) + 1;
    versions.set(`${kind}:${stream}`, next);
    return `('event-${index + 1}', '${kind}', '${stream}', ${next}, '${type}', '<48h>', 'system', '${JSON.stringify(payload)}', '{}', ${version})`;
  });
  return `${EVENTS} VALUES ${rows.join(", ")}`;
};
const metadata = (name: string, sequence: number, hours: number) =>
  `INSERT INTO orchestration_v2_projection_metadata (projection_name, schema_version, last_sequence, updated_at)
   VALUES ('${name}', 1, ${sequence}, '<${hours}h>')
   ON CONFLICT(projection_name) DO UPDATE SET last_sequence = excluded.last_sequence, updated_at = excluded.updated_at`;
const projected = (sequence: number) => metadata("thread-projections", sequence, 1);
const mark = (sequence: number, hours: number) => metadata("event-log-prune-mark", sequence, hours);
const prunedThrough = (sequence: number) => metadata("event-log-pruned-through", sequence, 30);

// The sequences of the interesting ones are beside them.
const kept: ReadonlyArray<Event> = [
  event("a", "thread.created"), // 1
  event("a", "turn-item.updated"), // 2: a retained event reads its prompt
  event("a", "turn-item.updated"), // 3: the head of b reads its prompt
  event("a", "turn-item.updated"), // 4
  event("a", "run.updated", { status: "running" }), // 5
  event("a", "run.updated", { status: "completed" }), // 6
  event("b", "turn-item.updated", { promptSequence: 4 }), // 7: superseded, so 4 may go
  event("b", "subagent.updated", { promptSequence: 3 }), // 8: the head of b
  event("a", "message.updated", { promptSequence: 6 }), // 9: not an event that reads a prompt
  event("a", "turn-item.updated", { promptSequence: "6" }), // 10: not a number
  event("a", "project.updated", {}, { kind: "project" }), // 11: a stream of its own
  event("imported", "legacy", {}, { version: 1 }), // 12
  event("half", "legacy", {}, { version: 1 }), // 13
  event("unknown", "legacy", {}, { version: 1 }), // 14
  event("imported", "legacy", {}, { version: 1, kind: "project" }), // 15
  event("a", "turn-item.updated"), // 16: the mark
  event("a", "turn-item.updated", { promptSequence: 2 }), // 17
  event("imported", "legacy", {}, { version: 1 }), // 18
  event("a", "turn-item.updated"), // 19
];
const legacy = [
  `INSERT INTO orchestration_v2_legacy_imports (thread_id, source_updated_at, shell_imported_at, transcript_imported_at)
   VALUES ('imported', '<48h>', '<48h>', '<48h>'), ('half', '<48h>', '<48h>', NULL)`,
  `INSERT INTO orchestration_command_receipts (command_id, aggregate_kind, aggregate_id, accepted_at, result_sequence, status, command_type)
   VALUES ('r1', 'thread', 'imported', '<48h>', 1, 'accepted', 'legacy'),
          ('r2', 'thread', 'imported', '<48h>', 1, 'accepted', 'thread.create'),
          ('r3', 'thread', 'half', '<48h>', 1, 'accepted', 'legacy'),
          ('r4', 'project', 'imported', '<48h>', 1, 'accepted', 'legacy'),
          ('r5', 'thread', 'gone', '<48h>', 1, 'accepted', 'legacy')`,
];
const seeded = [insertEvents(kept), ...legacy];
const many = Array.from({ length: 130 }, (_, index) =>
  index % 7 === 0
    ? event(`s${index % 3}`, "legacy", {}, { version: 1 })
    : event(
        `t${index % 4}`,
        "turn-item.updated",
        index % 11 === 0 ? { promptSequence: index } : {},
      ),
);
const importedMany = `INSERT INTO orchestration_v2_legacy_imports (thread_id, source_updated_at, shell_imported_at, transcript_imported_at)
   VALUES ('s0', '<48h>', '<48h>', '<48h>'), ('s1', '<48h>', '<48h>', '<48h>')`;

const message = (id: string, role: string, text: string) =>
  `INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, role, streaming, created_at, updated_at, payload_json, search_text)
   VALUES ('${id}', 'a', '${role}', 0, '<48h>', '<48h>', '${JSON.stringify({ text, createdBy: role === "user" ? "user" : "agent" })}', '${text}')`;
const messages = [
  message("m1", "user", "a needle"),
  message("m2", "assistant", "nothing"),
  message("m3", "assistant", "another needle"),
  message("m4", "user", "the last needle"),
  // Leaves a gap in the rowids, which VACUUM may close.
  "DELETE FROM orchestration_v2_projection_messages WHERE message_id IN ('m1', 'm2')",
];

const cases: ReadonlyArray<{ name: string; repair?: true; seed: ReadonlyArray<string> }> = [
  { name: "an empty database", seed: [] },
  { name: "the first pass only leaves a mark", seed: [...seeded, projected(19)] },
  { name: "a mark of less than a day", seed: [...seeded, projected(19), mark(16, 23)] },
  { name: "a mark of a day", seed: [...seeded, projected(19), mark(16, 25)] },
  { name: "projections behind the mark", seed: [...seeded, projected(6), mark(16, 25)] },
  {
    name: "a boundary after the mark",
    seed: [...seeded, projected(19), mark(4, 25), prunedThrough(10)],
  },
  { name: "nothing projected", seed: [...seeded, mark(16, 25)] },
  {
    name: "several pages",
    seed: [insertEvents(many), importedMany, projected(130), mark(120, 40)],
  },
  { name: "a repair", repair: true, seed: [...seeded, ...messages, projected(19), mark(16, 25)] },
  { name: "a repair of a new mark", repair: true, seed: [...seeded, ...messages, projected(19)] },
];

const reads = [
  "SELECT json_group_array(sequence) FROM (SELECT sequence FROM orchestration_events ORDER BY sequence)",
  "SELECT json_group_array(command_id) FROM (SELECT command_id FROM orchestration_command_receipts ORDER BY command_id)",
  `SELECT json_group_array(json_array(projection_name, schema_version, last_sequence, at)) FROM (
     SELECT *, CASE WHEN updated_at > '<0h>' THEN 'later' WHEN updated_at > '<1h>' THEN 'now' ELSE 'before' END AS at
     FROM orchestration_v2_projection_metadata
     WHERE projection_name IN ('thread-projections', 'event-log-prune-mark', 'event-log-pruned-through')
     ORDER BY projection_name)`,
  `SELECT json_group_array(message_id) FROM (
     SELECT messages.message_id FROM orchestration_v2_message_search AS search
     JOIN orchestration_v2_projection_messages AS messages ON messages.rowid = search.rowid
     WHERE orchestration_v2_message_search MATCH 'needle' ORDER BY messages.message_id)`,
  "SELECT json_array(auto_vacuum) FROM pragma_auto_vacuum",
  "SELECT json_group_array(integrity_check) FROM pragma_integrity_check",
];

const record = Effect.fn("record")(function* (
  { name, repair, seed }: (typeof cases)[number],
  index: number,
) {
  const filename = NodePath.join(goldenHome, `case-${index}.sqlite`);
  const open = NodeSqliteClient.layer({ filename });
  yield* Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql`PRAGMA auto_vacuum = 0`;
    yield* sql`PRAGMA journal_mode = WAL`;
    yield* runMigrations();
    for (const statement of seed) yield* sql.unsafe(timed(statement));
  }).pipe(Effect.provide(open));
  const pruned = yield* repair
    ? Effect.flatMap(DatabaseMaintenance.DatabaseMaintenance, (it) => it.compact(filename)).pipe(
        Effect.provide(DatabaseMaintenance.layer),
      )
    : Effect.flatMap(ProjectionMaintenance.ProjectionMaintenanceV2, (it) =>
        it.pruneEventStore(),
      ).pipe(Effect.provide(ProjectionMaintenance.layer.pipe(Layer.provideMerge(open))));
  const after = yield* Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const found: Array<string> = [];
    for (const read of reads) {
      const rows = yield* sql.unsafe<Record<string, string>>(timed(read));
      found.push(...Object.values(rows[0] ?? {}));
    }
    return found;
  }).pipe(Effect.provide(open));
  const { deletedEventCount, deletedReceiptCount } = pruned;
  return { name, repair: repair === true, seed, deletedEventCount, deletedReceiptCount, after };
});

const recorded = await Effect.runPromise(
  Effect.forEach(cases, record).pipe(Effect.provide(NodeServices.layer)),
);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify({ reads, cases: recorded }, null, 2)}\n`);
console.log(`${recorded.length} cases`);
