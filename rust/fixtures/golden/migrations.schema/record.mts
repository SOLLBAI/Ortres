// Records rust/fixtures/golden/migrations.schema: what Node's own Migrations.ts leaves in a new
// temporary database, once empty and once seeded with the V1 rows of the 055 and 066 tests.
//   node record.mts <checkout> <output folder>
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

const [checkout, outDir] = process.argv.slice(2) as [string, string];
const server = NodePath.join(checkout, "apps/server");
const persistence = NodePath.join(server, "src/persistence");
const temporary = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "migrations-golden-"));

// Bare imports of this file and of the extracted seeds resolve as if they were in apps/server.
const parentURL = NodeURL.pathToFileURL(NodePath.join(server, "record.mts")).href;
(NodeModule as any).registerHooks({
  resolve(specifier: string, context: any, next: any) {
    const bare = !/^(\.|\/|node:|file:|[A-Za-z]:)/.test(specifier);
    const own =
      context.parentURL === import.meta.url ||
      (!context.parentURL?.includes("/node_modules/") &&
        !context.parentURL?.startsWith(NodeURL.pathToFileURL(checkout).href));
    return next(specifier, bare && own ? { ...context, parentURL } : context);
  },
});

const Effect = await import("effect/Effect");
const SqlClient = await import("effect/sql/SqlClient");
const NodeSqliteClient = await import("@ortres/shared/nodeSqliteClient");
const { runMigrations } = await import(
  NodeURL.pathToFileURL(NodePath.join(persistence, "Migrations.ts")).href
);

type Row = Record<string, any>;
type Step = { migrateTo: number } | { sql: string; params: ReadonlyArray<string | number | null> };

const quoted = (name: string) => `"${name.replaceAll('"', '""')}"`;

const dump = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const schema = (yield* sql.unsafe(
    "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name",
  )) as Row[];
  const tables = schema.filter((row) => row.type === "table").map((row) => row.name as string);
  const tableInfo: Row = {};
  const rows: Row = {};
  for (const table of tables) {
    const columns = (yield* sql.unsafe(`PRAGMA table_xinfo(${quoted(table)})`)) as Row[];
    tableInfo[table] = columns.map((c) => [
      c.cid,
      c.name,
      c.type,
      c.notnull,
      c.dflt_value,
      c.pk,
      c.hidden,
    ]);
    if (table === "effect_sql_migrations") continue;
    const names = columns.filter((c) => c.hidden !== 1).map((c) => c.name as string);
    // quote() keeps the storage class: 1, 1.0, '1' and X'31' stay apart.
    const found = (yield* sql.unsafe(
      `SELECT ${names.map((name, i) => `quote(${quoted(name)}) AS c${i}`).join(", ")} FROM ${quoted(table)} ORDER BY ${names.map((_, i) => i + 1).join(", ")}`,
    )) as Row[];
    if (found.length > 0)
      rows[table] = { columns: names, rows: found.map((row) => names.map((_, i) => row[`c${i}`])) };
  }
  // The only clock value the chain writes; two runs differ nowhere else.
  const metadata = rows.orchestration_v2_projection_metadata;
  const updatedAt = metadata.columns.indexOf("updated_at");
  for (const row of metadata.rows) {
    if (!/^'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z'$/.test(row[updatedAt]))
      throw new Error("updated_at is not a clock value");
    row[updatedAt] = "<clock>";
  }
  const migrations = (
    (yield* sql.unsafe(
      "SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id",
    )) as Row[]
  ).map((row) => [row.migration_id, row.name]);
  return { migrations, schema, tableInfo, rows };
});

const withDatabase = (name: string, effect: any) =>
  Effect.runPromise(
    (effect as any).pipe(
      Effect.provide(NodeSqliteClient.layer({ filename: NodePath.join(temporary, name) })),
    ),
  ) as Promise<any>;

// The seed statements are cut out of the tests, so they cannot drift from them.
const between = (text: string, from: string, to: string) => {
  const start = text.indexOf(from);
  const end = text.indexOf(to, start);
  if (start < 0 || end < 0) throw new Error(`Seed markers not found: ${from} … ${to}`);
  return text.slice(start + from.length, end);
};
const test055 = NodeFS.readFileSync(
  NodePath.join(persistence, "Migrations/055_OrchestrationV2.application-event-source.test.ts"),
  "utf8",
).replaceAll("\r\n", "\n");
const test066 = NodeFS.readFileSync(
  NodePath.join(persistence, "Migrations/066_RepairClientSettlementTimestamps.test.ts"),
  "utf8",
).replaceAll("\r\n", "\n");
const seedFile = NodePath.join(temporary, "seeds.mts");
NodeFS.writeFileSync(
  seedFile,
  `import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
${test066.slice(test066.indexOf("const createdAt ="), test066.indexOf('layer("066'))}
export const seed055 = (sql: any) => Effect.gen(function* () {
${between(test055, "runMigrations({ toMigrationInclusive: 49 });", "yield* runMigrations();")}
});
export const seed066 = (sql: any) => Effect.gen(function* () {
let eventNumber = 0;
${between(test066, "let eventNumber = 0;", "const v1History = sql")}
});
`,
);
const { seed055, seed066 } = await import(NodeURL.pathToFileURL(seedFile).href);

const steps: Step[] = [];
const seeded = Effect.gen(function* () {
  const real = (yield* SqlClient.SqlClient) as any;
  const recording = (strings: TemplateStringsArray, ...params: any[]) =>
    Effect.suspend(() => {
      const text = strings.join("?");
      if (!/^\s*SELECT\b/.test(text)) steps.push({ sql: text, params });
      return real(strings, ...params);
    });
  const migrate = function* (id: number) {
    steps.push({ migrateTo: id });
    yield* runMigrations({ toMigrationInclusive: id });
  };
  yield* migrate(49);
  yield* seed055(recording);
  yield* migrate(64);
  yield* seed066(recording);
  yield* runMigrations();
  return yield* dump;
});

try {
  const empty = await withDatabase(
    "empty.sqlite",
    Effect.gen(function* () {
      yield* runMigrations();
      return yield* dump;
    }),
  );
  const data = await withDatabase("seeded.sqlite", seeded);
  for (const part of ["migrations", "schema", "tableInfo"]) {
    if (JSON.stringify(empty[part]) !== JSON.stringify(data[part]))
      throw new Error(`${part} depends on the data`);
  }
  NodeFS.mkdirSync(outDir, { recursive: true });
  const write = (name: string, value: unknown) =>
    NodeFS.writeFileSync(NodePath.join(outDir, name), `${JSON.stringify(value, null, 1)}\n`);
  write("head.json", empty);
  write("v1_seed.json", steps);
  write("v1_rows.json", data.rows);
  console.log({
    migrations: empty.migrations.length,
    objects: empty.schema.length,
    tables: Object.keys(empty.tableInfo).length,
    rows: Object.fromEntries(Object.entries<any>(empty.rows).map(([k, v]) => [k, v.rows.length])),
    steps: steps.length,
    seededRows: Object.fromEntries(
      Object.entries<any>(data.rows).map(([k, v]) => [k, v.rows.length]),
    ),
  });
} finally {
  NodeFS.rmSync(temporary, { recursive: true, force: true });
}
