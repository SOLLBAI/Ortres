// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real `t3 doctor` prints and changes.
import { requireGoldenPath } from "./rust-golden-home.ts";
import {
  makeDatabase,
  makeFolder,
  messageOf,
  plain,
  recordParsed,
  run,
  writeGolden,
} from "./rust-command-line-recorder.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

const [target] = process.argv.slice(2);
if (target === undefined)
  throw new Error("Usage: rust-command-line-doctor-golden.ts <output.json>");
const output = NodePath.resolve(target);

interface Case {
  readonly name: string;
  readonly args: ReadonlyArray<string>;
  /** Whether the database is that of a server, before `current` runs on it. */
  readonly isWhole?: boolean;
  readonly current?: ReadonlyArray<string>;
  /** Of `state.sqlite`: SQL, or a text that is not a database. */
  readonly legacy?: ReadonlyArray<string> | string;
  /** Keeps the lock of a running server. It records itself if this says who started it. */
  readonly server?: { readonly serviceManaged?: boolean };
  /** Whether another program has the database open. */
  readonly isOpen?: boolean;
}

const SHRINKS = "PRAGMA auto_vacuum = 2";
const GROWS = "PRAGMA auto_vacuum = 0; VACUUM";
const current = [
  "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY)",
  "CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY)",
  "INSERT INTO projection_projects VALUES ('one')",
  "INSERT INTO orchestration_v2_projection_threads VALUES ('one')",
];
const old = [
  "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, deleted_at TEXT)",
  "CREATE TABLE projection_threads (thread_id TEXT PRIMARY KEY, deleted_at TEXT)",
  "INSERT INTO projection_projects VALUES ('one', NULL), ('gone', '2026-01-01')",
  "INSERT INTO projection_threads VALUES ('one', NULL), ('gone', '2026-01-01')",
];
const freed = (bytes: number) => [
  "CREATE TABLE filler (value BLOB)",
  `INSERT INTO filler VALUES (zeroblob(${bytes}))`,
  "DELETE FROM filler",
];

const cases: ReadonlyArray<Case> = [
  { name: "no database", args: ["doctor"] },
  { name: "no database to repair", args: ["doctor", "--fix"] },
  { name: "not a database", args: ["doctor"], current: [] },
  { name: "nothing to repair", args: ["doctor", "--fix"], current: [SHRINKS, ...current] },
  { name: "a database that grows", args: ["doctor"], current },
  { name: "a dry run", args: ["doctor", "--dry-run"], current },
  {
    name: "a dry run with --fix",
    args: ["doctor", "--fix", "--dry-run"],
    isWhole: true,
    current: [GROWS],
  },
  {
    name: "space that is not worth it",
    args: ["doctor", "--fix"],
    current: [SHRINKS, ...current, ...freed(100_000)],
  },
  {
    name: "mebibytes",
    args: ["doctor", "--dry-run"],
    current: [SHRINKS, ...current, ...freed(3_000_000)],
  },
  { name: "a repair", args: ["doctor", "--fix"], isWhole: true, current: [GROWS] },
  { name: "a repair that fails", args: ["doctor", "--fix"], current },
  {
    name: "a server that someone started",
    args: ["doctor", "--fix"],
    isWhole: true,
    current: [GROWS],
    server: { serviceManaged: false },
  },
  {
    name: "a server of the service",
    args: ["doctor", "--fix"],
    isWhole: true,
    current: [GROWS],
    server: { serviceManaged: true },
  },
  {
    name: "a server that did not say who it is",
    args: ["doctor", "--fix"],
    isWhole: true,
    current: [GROWS],
    server: {},
  },
  {
    name: "a dry run beside a server",
    args: ["doctor", "--dry-run"],
    isWhole: true,
    current: [GROWS],
    server: { serviceManaged: false },
  },
  {
    name: "another program",
    args: ["doctor", "--fix"],
    isWhole: true,
    current: [GROWS],
    isOpen: true,
  },
  { name: "an old database", args: ["doctor"], current: [SHRINKS, ...current], legacy: old },
  {
    name: "an old database that --fix keeps",
    args: ["doctor", "--fix"],
    current: [SHRINKS, ...current],
    legacy: old,
  },
  {
    name: "an old database beside one to repair",
    args: ["doctor", "--fix"],
    isWhole: true,
    current: [
      GROWS,
      "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at) VALUES ('one', 'One', '/one', '[]', '2026-01-01', '2026-01-01')",
    ],
    legacy: [...old, "DELETE FROM projection_threads"],
  },
  {
    name: "an old database with more",
    args: ["doctor", "--fix"],
    current: [SHRINKS, ...current],
    legacy: [
      ...old,
      "INSERT INTO projection_projects VALUES ('two', NULL)",
      "INSERT INTO projection_threads VALUES ('two', NULL), ('three', NULL)",
    ],
  },
  {
    name: "an old database that cannot be read",
    args: ["doctor", "--fix"],
    current: [SHRINKS, ...current],
    legacy: "Not a database",
  },
];

const change = (path: string, sql: ReadonlyArray<string>) => {
  const database = new NodeSqlite.DatabaseSync(path);
  for (const statement of sql) database.exec(statement);
  return database;
};

/** What differs with the version of SQLite or the machine. */
const alike = (text: string, folder: string, isWhole: boolean) => {
  const same = plain(text, folder)
    // The error with its stack, which `message` has.
    .replace(/^\[[\d:.]+\] ERROR \(#[\s\S]*/mu, "")
    .replaceAll(`process ${process.pid}`, "process <pid>")
    .replace(/\d+:\d\d(?=[\]:])/gu, "<elapsed>");
  return isWhole ? same.replace(/[\d.]+ [KMG]iB/gu, "<size>") : same;
};

const record = async (each: Case, index: number) => {
  const folder = makeFolder(`doctor-${index}`);
  const state = requireGoldenPath(NodePath.join(folder, "home", "userdata"));
  const path = NodePath.join(state, "statev2.sqlite");
  const open: Array<NodeSqlite.DatabaseSync> = [];
  if (each.isWhole) await makeDatabase(folder);
  if (each.current !== undefined) {
    NodeFS.mkdirSync(state, { recursive: true });
    if (each.current.length === 0) NodeFS.writeFileSync(path, "Not a database");
    else {
      const database = change(path, each.current);
      if (each.isOpen) {
        database.exec("SELECT * FROM projection_projects");
        open.push(database);
      } else database.close();
    }
  }
  const legacy = NodePath.join(state, "state.sqlite");
  if (typeof each.legacy === "string") NodeFS.writeFileSync(legacy, each.legacy);
  else if (each.legacy !== undefined) change(legacy, each.legacy).close();
  if (each.server !== undefined) {
    open.push(change(NodePath.join(state, "server-owner.sqlite"), ["BEGIN EXCLUSIVE"]));
    if (each.server.serviceManaged !== undefined) {
      const runtime = {
        version: 1,
        pid: process.pid,
        port: 1,
        origin: "http://127.0.0.1:1",
        startedAt: "2026-01-01T00:00:00.000Z",
        serviceManaged: each.server.serviceManaged,
      };
      NodeFS.writeFileSync(NodePath.join(state, "server-runtime.json"), JSON.stringify(runtime));
    }
  }
  const result = await run(each.args, folder);
  for (const database of open) database.close();
  const said = (text: string) => alike(text, folder, each.isWhole === true);
  let autoVacuum: unknown = null;
  if (each.current !== undefined && each.current.length > 0) {
    const database = change(path, []);
    autoVacuum = database.prepare("PRAGMA auto_vacuum").get()?.auto_vacuum;
    database.close();
  }
  const recorded = {
    ...each,
    code: result.code,
    stdout: said(result.stdout),
    message: result.code === 0 ? null : said(messageOf(result)),
    left: { autoVacuum, legacy: NodeFS.existsSync(legacy) },
  };
  if (result.code === 0 && result.stderr !== "") throw new Error(result.stderr);
  return recorded;
};

const recorded: Array<unknown> = [];
for (const [index, each] of cases.entries()) recorded.push(await record(each, index));

writeGolden(output, {
  cases: recorded,
  parsed: await recordParsed([
    ["doctor", "--help"],
    ["doctor", "extra"],
    ["doctor", "--fix=maybe"],
    ["doctor", "--dry-run", "--dry-run"],
    ["doctor", "--fixx"],
    ["doctor", "--dev-url", "nothing"],
  ]),
});
