/** A database as an older version of Ortres left it, with rows of a scenario. */
import * as NodeModule from "node:module";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";
import { nodeRoot } from "./node-reference.mjs";

/** Node's own migrations up to `head`, so that the tables are those that version had. */
async function makeTables(repoRoot, file, head) {
  const server = NodePath.join(nodeRoot, "apps/server");
  const { resolve } = NodeModule.createRequire(NodePath.join(server, "package.json"));
  const load = (path) => import(NodeURL.pathToFileURL(path).href);
  const [Effect, Logger, NodeSqliteClient, { runMigrations }] = await Promise.all([
    load(resolve("effect/Effect")),
    load(resolve("effect/Logger")),
    load(NodePath.join(nodeRoot, "packages/shared/src/nodeSqliteClient.ts")),
    load(NodePath.join(server, "src/persistence/Migrations.ts")),
  ]);
  await Effect.runPromise(
    runMigrations({ toMigrationInclusive: head }).pipe(
      Effect.provide(NodeSqliteClient.layer({ filename: file })),
      Effect.provide(Logger.layer([])),
    ),
  );
}

/**
 * Writes to `file` a database at migration `head` with the rows of `source`, as far as the older
 * tables have room for them. Who may sign in is left out.
 */
export async function makeOldDatabase({ repoRoot, source, file, head }) {
  await makeTables(repoRoot, file, head);
  const database = new NodeSqlite.DatabaseSync(file, { enableForeignKeyConstraints: false });
  try {
    database.prepare("ATTACH ? AS source").run(source);
    const tablesOf = (schema) =>
      database.prepare(`SELECT name, sql FROM ${schema}.sqlite_schema WHERE type = 'table'`).all();
    const columnsOf = (schema, table) =>
      database
        .prepare("SELECT name FROM pragma_table_info(?, ?)")
        .all(table, schema)
        .map(({ name }) => name);
    const kept = new Set(tablesOf("source").map(({ name }) => name));
    const tables = tablesOf("main");
    // SQLite and the triggers fill the tables of a full-text index themselves.
    const virtual = tables
      .filter(({ sql }) => /^CREATE VIRTUAL/i.test(sql))
      .map(({ name }) => name);
    const isRow = ({ name }) =>
      kept.has(name) &&
      !/^(?:sqlite_|auth_|effect_sql_migrations$)/.test(name) &&
      !virtual.some((index) => name === index || name.startsWith(`${index}_`));
    database.exec("BEGIN");
    for (const { name } of tables.filter(isRow)) {
      const there = columnsOf("source", name);
      const columns = columnsOf("main", name).filter((column) => there.includes(column));
      const list = columns.map((column) => `"${column}"`).join(", ");
      database.exec(
        `INSERT OR REPLACE INTO main."${name}" (${list}) SELECT ${list} FROM source."${name}"`,
      );
    }
    database.exec("COMMIT; DETACH source; PRAGMA journal_mode = WAL;");
  } finally {
    database.close();
  }
}

/** The last migration a database has. */
export function headOf(file) {
  const database = new NodeSqlite.DatabaseSync(file, { readOnly: true });
  try {
    return database.prepare("SELECT MAX(migration_id) AS head FROM effect_sql_migrations").get()
      .head;
  } finally {
    database.close();
  }
}
