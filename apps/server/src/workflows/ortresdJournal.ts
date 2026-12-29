import * as Clock from "effect/Clock";
import { SqlMessageStorage } from "effect/cluster";
import * as Effect from "effect/Effect";
import * as Hash from "effect/Hash";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";

/**
 * ortresd runs workflows on a journal of its own (rust/crates/ortresd/src/workflows/workflow_engine).
 * Whoever starts an engine takes the unfinished runs of the other one first, so it does not matter
 * how that one ended. A run moves in one transaction and is only ever in one of the two.
 */

type JournalRow = { readonly kind: string; readonly name: string; readonly value_json: string };
type RunRow = {
  readonly run_id: string;
  readonly engine_tag: string;
  readonly idempotency_key: string;
  readonly input_json: string | null;
};
type Message = {
  readonly entityType: string;
  readonly tag: string;
  readonly key: string;
  readonly payload: unknown;
  readonly deliverAt?: number;
  /** With one, the message is dealt with. */
  readonly reply?: unknown;
};

const CLOCK_ENTITY = "Workflow/-/DurableClock";
const DAMAGED = "A saved result of this run cannot be read. Resuming the run does that step again.";
const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown));
const encodeJson = Schema.encodeSync(Schema.fromJsonString(Schema.Unknown));
const succeeded = (value: unknown) => ({ _tag: "Success", value });
// `Sharding.getShardId`, with the shards of the default configuration.
const shardOf = (runId: string) => `default:${Math.abs(Hash.string(runId) % 300) + 1}`;

/** The run as the messages the engine would hold of it, its own first. */
const messagesOf = (run: RunRow, rows: ReadonlyArray<JournalRow>, now: number) => {
  const entityType = `Workflow/${run.engine_tag}`;
  const deferred = (name: string, value: unknown): Message => ({
    entityType,
    tag: "deferred",
    key: name,
    payload: { name, exit: succeeded(value) },
    reply: succeeded(succeeded(value)),
  });
  const messages: Array<Message> = [];
  let failed: string | undefined;
  let started: unknown;
  for (const { kind, name, value_json } of rows) {
    const read = decodeJson(value_json);
    // Doing a finished step again is for a person to decide, so a damaged row holds the run.
    if (read._tag === "None") {
      failed = DAMAGED;
      continue;
    }
    const value = read.value;
    if (kind === "run") started = (value as { readonly input?: unknown }).input ?? null;
    else if (kind === "failed") failed ??= String(value);
    else if (kind === "deferred") messages.push(deferred(name, value));
    else if (kind === "activity") {
      messages.push({
        entityType,
        tag: "activity",
        key: `${name}/1`,
        payload: { name, attempt: 1, withTransaction: false },
        reply: succeeded({ _tag: "Complete", exit: succeeded(value) }),
      });
    } else if (kind === "clock" && typeof value === "number") {
      const over = value <= now;
      messages.push({
        entityType: CLOCK_ENTITY,
        tag: "run",
        key: name,
        payload: { name, workflowName: run.engine_tag, wakeUp: value },
        deliverAt: value,
        ...(over ? { reply: succeeded(null) } : {}),
      });
      if (over) messages.push(deferred(`DurableClock/${name}`, null));
    }
  }
  const stored = run.input_json === null ? undefined : decodeJson(run.input_json);
  const input = started ?? (stored?._tag === "Some" ? stored.value : null);
  const first: Message = {
    entityType,
    tag: "run",
    key: "",
    payload: { idempotencyKey: run.idempotency_key, input },
    // Without a reply the engine goes over the body again, and takes what came meanwhile. A failed
    // run must not do that before someone resumes it.
    ...(failed === undefined
      ? {}
      : {
          reply: succeeded({
            _tag: "Suspended",
            cause: [{ _tag: "Die", defect: { name: "Error", message: failed } }],
            failed: true,
          }),
        }),
  };
  return [first, ...messages];
};

const takeRun = Effect.fn("ortresdJournal.takeRun")(function* (run: RunRow, now: number) {
  const sql = yield* SqlClient.SqlClient;
  const rows = yield* sql<JournalRow>`
    SELECT kind, name, value_json FROM workflow_engine_journal
    WHERE run_id = ${run.run_id} ORDER BY kind, name
  `;
  yield* sql`
    DELETE FROM cluster_replies WHERE request_id IN (
      SELECT request_id FROM cluster_messages
      WHERE entity_type LIKE 'Workflow/%' AND entity_id = ${run.run_id}
    )
  `;
  yield* sql`
    DELETE FROM cluster_messages
    WHERE entity_type LIKE 'Workflow/%' AND entity_id = ${run.run_id}
  `;
  // After every id there is: the engine's own grow with time.
  const [last] = yield* sql<{ readonly id: bigint | number }>`
    SELECT MAX(
      (SELECT COALESCE(MAX(id), 0) FROM cluster_messages),
      (SELECT COALESCE(MAX(id), 0) FROM cluster_replies)
    ) AS id
  `;
  let id = BigInt(last?.id ?? 0);
  for (const message of messagesOf(run, rows, now)) {
    const messageId = (id += 1n);
    const replyId = message.reply === undefined ? null : (id += 1n);
    yield* sql`
      INSERT INTO cluster_messages (
        id, message_id, shard_id, entity_type, entity_id, kind, tag, payload,
        headers, processed, request_id, last_reply_id, deliver_at
      ) VALUES (
        ${messageId}, ${`${message.entityType}/${run.run_id}/${message.tag}/${message.key}`},
        ${shardOf(run.run_id)}, ${message.entityType}, ${run.run_id}, 0, ${message.tag},
        ${encodeJson(message.payload)}, '{}', ${replyId === null ? 0 : 1}, ${messageId},
        ${replyId}, ${message.deliverAt ?? null}
      )
    `;
    if (replyId !== null) {
      yield* sql`
        INSERT INTO cluster_replies (id, kind, request_id, payload)
        VALUES (${replyId}, 0, ${messageId}, ${encodeJson(message.reply)})
      `;
    }
  }
  yield* sql`DELETE FROM workflow_engine_journal WHERE run_id = ${run.run_id}`;
});

const take = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const journal = yield* sql`
    SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'workflow_engine_journal'
  `;
  if (journal.length === 0) return;
  const runs = yield* sql<RunRow>`
    SELECT run_id, engine_tag, idempotency_key, input_json FROM workflow_runs
    WHERE ended_at IS NULL AND run_id IN (
      SELECT run_id FROM workflow_engine_journal WHERE kind = 'run'
    )
    ORDER BY started_at, rowid
  `;
  const now = yield* Clock.currentTimeMillis;
  for (const run of runs) yield* sql.withTransaction(takeRun(run, now));
  yield* sql`
    DELETE FROM workflow_engine_journal
    WHERE run_id IN (SELECT run_id FROM workflow_runs WHERE ended_at IS NOT NULL)
  `;
}).pipe(Effect.withSpan("ortresdJournal.take"));

/**
 * Built before the engine, which then finds the runs among its own. Without them the engine must
 * not start: a run would look like one that has done nothing.
 */
export const layerTaken = Layer.effectDiscard(Effect.orDie(take)).pipe(
  Layer.provide(SqlMessageStorage.layerMigrations({})),
);
