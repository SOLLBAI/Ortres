// @effect-diagnostics nodeBuiltinImport:off - Drives both worker kinds directly, outside any Effect.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeWorkerThreads from "node:worker_threads";

import { afterAll, describe, expect, it } from "@effect/vitest";

import {
  loadNativeSqliteWorker,
  startNativeCheckpointThread,
  startNativeSqliteThread,
} from "./nativeSqliteWorker.ts";
import { checkpointWorkerSource, workerSource } from "./nodeSqliteClient.ts";

// The native thread replaces the node:sqlite worker script, so it is checked the way a port is:
// the same messages go to the original and to the port, and every reply must match.
const native = loadNativeSqliteWorker();

const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-native-sqlite-"));
afterAll(() => NodeFS.rmSync(directory, { recursive: true, force: true }));

interface Options {
  readonly readOnly?: boolean;
  readonly requireWal?: boolean;
}

type Request =
  | { readonly type: "close" }
  | {
      readonly sql: string;
      readonly params?: ReadonlyArray<unknown>;
      readonly cached?: boolean;
      readonly values?: boolean;
      readonly raw?: boolean;
      readonly safeIntegers?: boolean;
      readonly savepoints?: ReadonlyArray<string>;
    };

let databases = 0;
const makeDatabase = (setup?: (db: NodeSqlite.DatabaseSync) => void) => {
  const filename = NodePath.join(directory, `db-${databases++}.sqlite`);
  if (setup !== undefined) {
    const db = new NodeSqlite.DatabaseSync(filename);
    setup(db);
    db.close();
  }
  return filename;
};

const copyDatabase = (filename: string) => {
  const copy = `${filename}.${databases++}.sqlite`;
  if (NodeFS.existsSync(filename)) NodeFS.copyFileSync(filename, copy);
  return copy;
};

const replay = async (
  kind: "js" | "native",
  filename: string,
  options: Options,
  requests: ReadonlyArray<Request>,
): Promise<Array<unknown>> => {
  const threadOptions = {
    filename,
    readOnly: options.readOnly ?? false,
    requireWal: options.requireWal ?? false,
    prepareCacheSize: 200,
  };
  const thread =
    kind === "js"
      ? new NodeWorkerThreads.Worker(workerSource, {
          eval: true,
          workerData: { ...threadOptions, allowExtension: false },
        })
      : startNativeSqliteThread(native!, threadOptions);
  const replies: Array<unknown> = [];
  const expected = 1 + requests.filter((request) => !("type" in request)).length;
  const closing = requests.some((request) => "type" in request);
  const received = new Int32Array(new SharedArrayBuffer(Int32Array.BYTES_PER_ELEMENT));
  const rows = new Map<number, Array<unknown>>();
  await new Promise<void>((resolve) => {
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      resolve();
    };
    thread.on("message", (reply: { id?: number; rows?: Array<unknown>; more?: boolean }) => {
      // The JS worker splits large results; the client joins them, so compare joined results.
      if (reply.id !== undefined && reply.more === true) {
        rows.set(reply.id, [...(rows.get(reply.id) ?? []), ...reply.rows!]);
        Atomics.store(received, 0, 1);
        Atomics.notify(received, 0);
        return;
      }
      const earlier = reply.id === undefined ? undefined : rows.get(reply.id);
      replies.push(
        earlier === undefined ? reply : { ...reply, rows: [...earlier, ...reply.rows!] },
      );
      if (!closing && replies.length === expected) finish();
    });
    thread.on("exit", (code: number) => {
      replies.push({ exit: code });
      finish();
    });
    let id = 0;
    for (const request of requests) {
      const message =
        "type" in request
          ? request
          : {
              id: id++,
              params: [],
              cached: true,
              values: false,
              raw: false,
              safeIntegers: false,
              savepoints: [],
              received,
              ...request,
            };
      // oxlint-disable-next-line unicorn/require-post-message-target-origin -- Node workers do not accept a target origin.
      thread.postMessage(message);
    }
  });
  const result = [...replies];
  if (!closing) await thread.terminate();
  return result;
};

const matches = async (
  requests: ReadonlyArray<Request>,
  options: Options = {},
  setup?: (db: NodeSqlite.DatabaseSync) => void,
) => {
  const filename = makeDatabase(setup);
  const original = await replay("js", copyDatabase(filename), options, requests);
  const port = await replay("native", copyDatabase(filename), options, requests);
  expect(port).toEqual(original);
  return original;
};

const values: ReadonlyArray<unknown> = [
  0,
  -0,
  1,
  1.5,
  -2.25,
  2 ** 53,
  Number.MAX_SAFE_INTEGER,
  NaN,
  Infinity,
  -Infinity,
  10n,
  -(2n ** 63n),
  2n ** 63n - 1n,
  2n ** 70n,
  "",
  "plain",
  "é😀 中文",
  "nul\u0000inside",
  null,
  true,
  false,
  undefined,
  new Uint8Array([1, 2, 3]),
  new Uint8Array(0),
  Buffer.from("buffer"),
  new Int16Array([1, -1]),
  new Uint8Array([9, 8, 7, 6]).subarray(1, 3),
  new DataView(new ArrayBuffer(3)),
  new ArrayBuffer(2),
  [1, 2],
];

describe.skipIf(native === undefined)("native SQLite worker matches the node:sqlite worker", () => {
  it("binds and reads every kind of value", async () => {
    const requests: Array<Request> = [
      { sql: "CREATE TABLE t (x, i INTEGER, r REAL, s TEXT, b BLOB)" },
    ];
    for (const value of values) {
      requests.push({
        sql: "INSERT INTO t VALUES (?, ?, ?, ?, ?)",
        params: [value, value, value, value, value],
        raw: true,
      });
    }
    requests.push(
      {
        sql: "SELECT rowid, x, typeof(x) tx, i, typeof(i) ti, r, s, typeof(s) ts, b, typeof(b) tb FROM t",
      },
      { sql: "SELECT rowid, x, i FROM t", values: true },
      { sql: "SELECT rowid, x, i FROM t", safeIntegers: true },
    );
    await matches(requests);
  });

  it("reads integers outside the safe range only as BigInts", async () => {
    await matches([
      { sql: "SELECT 9007199254740991 a, -9007199254740991 b" },
      { sql: "SELECT 9007199254740992 a" },
      { sql: "SELECT -9007199254740993 a" },
      { sql: "SELECT 9007199254740993 a", safeIntegers: true },
      { sql: "SELECT 1 a, 2.0 b, 2.5 c", safeIntegers: true },
      { sql: "SELECT 9223372036854775807 a", safeIntegers: true, values: true },
    ]);
  });

  it("names columns the way node:sqlite does", async () => {
    await matches([
      { sql: "SELECT 1 a, 2 a" },
      { sql: "SELECT 1, 'x' AS \"weird name\", 3 AS __proto__, 4 AS constructor, 5 AS toString" },
      { sql: "SELECT 1 a, 2 b", values: true },
      { sql: "SELECT 1 WHERE 0" },
      { sql: "SELECT 1 a; SELECT 2 b" },
    ]);
  });

  it("binds named and positional parameters", async () => {
    await matches([
      { sql: "SELECT :a a, $b b, @c c", params: [{ a: 1, $b: 2, c: 3 }] },
      { sql: "SELECT :a a, $b b", params: [{ a: 1 }] },
      { sql: "SELECT :a a, ? p, ? q", params: [{ a: 1 }, 5, 6] },
      { sql: "SELECT ? a", params: [{ a: 1 }] },
      { sql: "SELECT ?1 a, ?1 b, ?2 c", params: [1, 2] },
      { sql: "SELECT ? a", params: [1, 2] },
      { sql: "SELECT ? a, ? b", params: [1] },
      { sql: "SELECT :a a", params: [{ a: undefined }] },
      { sql: "SELECT ? a", params: [{ a: 1 }, { b: 2 }] },
    ]);
  });

  it("reports SQLite errors with the same codes", async () => {
    await matches([
      { sql: "selec 1" },
      { sql: 'SELECT "missing" x' },
      { sql: "SELECT * FROM nowhere" },
      { sql: "CREATE TABLE u (a PRIMARY KEY, b NOT NULL, c REFERENCES u(a))" },
      { sql: "INSERT INTO u VALUES (1, 1, NULL)", raw: true },
      { sql: "INSERT INTO u VALUES (1, 1, NULL)", raw: true },
      { sql: "INSERT INTO u VALUES (2, NULL, NULL)", raw: true },
      { sql: "INSERT INTO u VALUES (3, 1, 99)", raw: true },
      { sql: "SELECT json_extract('{', '$.a')" },
      { sql: "SELECT sqrt(16) s, json_extract('{\"a\":[1,2]}', '$.a[1]') j, printf('%05d', 7) p" },
      { sql: "" },
      { sql: "-- only a comment" },
    ]);
  });

  it("reuses a cached statement after it failed", async () => {
    await matches([
      { sql: "CREATE TABLE k (a PRIMARY KEY)" },
      { sql: "INSERT INTO k VALUES (?)", params: [1], raw: true },
      { sql: "INSERT INTO k VALUES (?)", params: [1], raw: true },
      { sql: "INSERT INTO k VALUES (?)", params: [2], raw: true },
      { sql: "SELECT a FROM k ORDER BY a" },
    ]);
  });

  it("runs transactions and savepoints", async () => {
    await matches([
      { sql: "CREATE TABLE s (a)" },
      { sql: "BEGIN", cached: false },
      { sql: "INSERT INTO s VALUES (1)", savepoints: ["SAVEPOINT effect_sql_1"] },
      { sql: "ROLLBACK TO SAVEPOINT effect_sql_1", cached: false },
      { sql: "INSERT INTO s VALUES (2)" },
      { sql: "RELEASE SAVEPOINT effect_sql_1", cached: false },
      { sql: "COMMIT", cached: false },
      { sql: "SELECT a FROM s" },
      { sql: "ROLLBACK", cached: false },
      { sql: "SELECT 1", savepoints: ["SAVEPOINT effect_sql_2", "not sql"] },
      { sql: "INSERT INTO s VALUES (3) RETURNING a, rowid" },
      { sql: "UPDATE s SET a = a + 10", raw: true },
      { sql: "UPDATE s SET a = a + 10", raw: true, safeIntegers: true },
      { sql: "DELETE FROM s" },
    ]);
  });

  it("returns every row of a large result", async () => {
    const [, , , , large] = await matches([
      { sql: "CREATE TABLE big (a, b)" },
      {
        sql: "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 40000) INSERT INTO big SELECT i, printf('%0200d', i) FROM n",
      },
      { sql: "SELECT count(*) c FROM big" },
      { sql: "SELECT a, b FROM big ORDER BY a" },
    ]);
    expect((large as { rows: Array<unknown> }).rows).toHaveLength(40000);
  });

  it("opens read-only and refuses writes", async () => {
    await matches(
      [
        { sql: "SELECT a FROM r" },
        { sql: "INSERT INTO r VALUES (2)" },
        { sql: "PRAGMA query_only" },
      ],
      { readOnly: true },
      (db) => db.exec("CREATE TABLE r (a); INSERT INTO r VALUES (1);"),
    );
  });

  it("refuses a reader on a database outside WAL mode", async () => {
    await matches([{ sql: "SELECT 1" }], { readOnly: true, requireWal: true }, (db) =>
      db.exec("CREATE TABLE w (a)"),
    );
  });

  it("serves a reader on a WAL database", async () => {
    await matches(
      [{ sql: "SELECT count(*) c FROM w" }, { sql: "PRAGMA journal_mode" }],
      {
        readOnly: true,
        requireWal: true,
      },
      (db) => db.exec("PRAGMA journal_mode = WAL; CREATE TABLE w (a); INSERT INTO w VALUES (1);"),
    );
  });

  it("reports a database it cannot open", async () => {
    await matches([{ sql: "SELECT 1" }], { readOnly: true });
    const garbage = makeDatabase();
    NodeFS.writeFileSync(garbage, "this is not a database, only text long enough to fill a header");
    const original = await replay("js", copyDatabase(garbage), {}, [{ sql: "SELECT 1" }]);
    const port = await replay("native", copyDatabase(garbage), {}, [{ sql: "SELECT 1" }]);
    expect(port).toEqual(original);
  });

  it("closes the database and exits cleanly", async () => {
    await matches([
      { sql: "PRAGMA journal_mode = WAL" },
      { sql: "CREATE TABLE c (a)" },
      { type: "close" },
    ]);
  });

  describe("checkpointer", () => {
    // A writer that holds the WAL open with automatic checkpoints off, so frames pile up.
    const withFrames = (rows: number) => {
      const filename = makeDatabase();
      const writer = new NodeSqlite.DatabaseSync(filename);
      writer.exec("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; CREATE TABLE f (a)");
      const insert = writer.prepare("INSERT INTO f VALUES (?)");
      for (let index = 0; index < rows; index++) insert.run(`${index}`.repeat(500));
      return { filename, writer };
    };

    const checks = async (
      kind: "js" | "native",
      filename: string,
      options: { frames: number; idleMs: number },
      replies: number,
    ) => {
      const checkpointOptions = { filename, ...options };
      const thread =
        kind === "js"
          ? new NodeWorkerThreads.Worker(checkpointWorkerSource, {
              eval: true,
              workerData: checkpointOptions,
            })
          : startNativeCheckpointThread(native!, checkpointOptions);
      const received: Array<unknown> = [];
      await new Promise<void>((resolve) => {
        thread.on("message", (message: unknown) => {
          received.push(message);
          if (received.length === replies) resolve();
        });
        // oxlint-disable-next-line unicorn/require-post-message-target-origin -- Node workers do not accept a target origin.
        thread.postMessage(0);
      });
      await thread.terminate();
      return received;
    };

    const compare = async (options: { frames: number; idleMs: number }, replies: number) => {
      const results = [];
      for (const kind of ["js", "native"] as const) {
        const { filename, writer } = withFrames(40);
        results.push(await checks(kind, filename, options, replies));
        writer.close();
      }
      expect(results[1]).toEqual(results[0]);
      return results[0]!;
    };

    it("checkpoints once the WAL holds enough frames", async () => {
      const [state] = await compare({ frames: 5, idleMs: 10_000 }, 1);
      expect(state).toMatchObject({ type: "checked" });
    });

    it("catches up when writes pause", async () => {
      const [first, second] = await compare({ frames: 100_000, idleMs: 20 }, 2);
      expect(first).toMatchObject({ checkpointed: 0 });
      expect(second).toMatchObject({ type: "checked" });
    });

    it("reports a database it cannot open", async () => {
      const filename = NodePath.join(directory, "missing", "nowhere.sqlite");
      const original = await checks("js", filename, { frames: 5, idleMs: 20 }, 1);
      const port = await checks("native", filename, { frames: 5, idleMs: 20 }, 1);
      expect(port).toEqual(original);
    });
  });
});
