// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real server makes in an empty home, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerE2eeIdentity from "../src/auth/ServerE2eeIdentity.ts";
import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import * as ServerConfig from "../src/config.ts";
import * as Sqlite from "../src/persistence/Sqlite.ts";

const [output] = process.argv.slice(2);
if (output === undefined) throw new Error("Usage: rust-without-node-golden.ts <output.json>");

const layerIn = (name: string) =>
  ServerConfig.layerTest(process.cwd(), requireGoldenPath(NodePath.join(goldenHome, name))).pipe(
    Layer.provideMerge(NodeServices.layer),
    Layer.provideMerge(NodeCrypto.layer),
  );

/** What the first server that asks for the identity leaves, by what it finds. */
const identity = Effect.fn("identity")(function* (found: number | undefined) {
  const { secretsDir } = yield* ServerConfig.ServerConfig;
  const before = found === undefined ? undefined : Buffer.alloc(found, 7);
  NodeFS.mkdirSync(secretsDir, { recursive: true });
  if (before !== undefined) {
    NodeFS.writeFileSync(NodePath.join(secretsDir, "e2ee-identity-seed-v1.bin"), before);
  }
  const ask = Effect.gen(function* () {
    return yield* (yield* ServerE2eeIdentity.ServerE2eeIdentity).getDescriptor;
  }).pipe(
    Effect.provide(
      ServerE2eeIdentity.layer.pipe(Layer.provide(ServerSecretStore.layer), Layer.fresh),
    ),
    Effect.exit,
  );
  const first = yield* ask;
  const second = yield* ask;
  const files = NodeFS.readdirSync(secretsDir);
  const [name = ""] = files;
  const after = NodeFS.readFileSync(NodePath.join(secretsDir, name));
  return {
    found: found ?? null,
    files,
    bytes: after.length,
    kept: before?.equals(after) ?? null,
    loads: Exit.isSuccess(first),
    sameAgain:
      Exit.isSuccess(first) && Exit.isSuccess(second)
        ? first.value.publicKeyBase64Url === second.value.publicKeyBase64Url
        : null,
    failure: Exit.isFailure(first) ? Cause.pretty(first.cause).split("\n")[0] : null,
  };
});

/** The settings that stay in the file, read by a connection that sets none. */
const database = Effect.gen(function* () {
  const { dbPath } = yield* ServerConfig.ServerConfig;
  yield* Effect.scoped(
    Effect.gen(function* () {
      yield* (yield* SqlClient.SqlClient)`SELECT 1`;
    }).pipe(Effect.provide(Sqlite.layerConfig)),
  );
  const files = NodeFS.readdirSync(NodePath.dirname(dbPath)).filter((name) =>
    name.startsWith(NodePath.basename(dbPath)),
  );
  const file = new NodeSqlite.DatabaseSync(dbPath, { readOnly: true });
  try {
    const pragma = (name: string) => Object.values(file.prepare(`PRAGMA ${name}`).get() ?? {})[0];
    const names = [
      "application_id",
      "auto_vacuum",
      "encoding",
      "journal_mode",
      "page_size",
      "user_version",
    ];
    return {
      files,
      pragmas: Object.fromEntries(names.map((name) => [name, pragma(name)])),
      schema: file
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")
        .all(),
      migrations: file
        .prepare("SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id")
        .all()
        .map((row) => [row.migration_id, row.name]),
    };
  } finally {
    file.close();
  }
});

try {
  const identities = [];
  for (const found of [undefined, 32, 0, 31, 33]) {
    identities.push(
      await Effect.runPromise(
        identity(found).pipe(Effect.provide(layerIn(`identity-${found ?? "none"}`))),
      ),
    );
  }
  const made = await Effect.runPromise(database.pipe(Effect.provide(layerIn("database"))));
  // The schema itself is in migrations.schema/head.json, which the port is compared with.
  const head = JSON.parse(
    NodeFS.readFileSync(
      new URL("../../../rust/fixtures/golden/migrations.schema/head.json", import.meta.url),
      "utf8",
    ),
  );
  for (const part of ["schema", "migrations"] as const) {
    if (JSON.stringify(made[part]) !== JSON.stringify(head[part])) {
      throw new Error(`${part} of a new database is not that of migrations.schema/head.json`);
    }
  }
  const golden = { identities, database: { files: made.files, pragmas: made.pragmas } };
  NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
  NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
  console.log(JSON.stringify(golden, undefined, 1));
} finally {
  NodeFS.rmSync(root, { recursive: true, force: true });
}
