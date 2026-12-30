/** `node --test rust/tools/trial/trial.test.mjs`. Every home here is made up. */
import * as NodeAssert from "node:assert/strict";
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeTest from "node:test";

import { backupDatabase } from "./database.mjs";
import { checkFolders, isWithin, Refusal } from "./folders.mjs";
import { heldEnvironment, heldSettings } from "./home.mjs";
import { makeHome } from "./make-home.mjs";
import { trial } from "./run.mjs";

const REPO_ROOT = NodePath.resolve(import.meta.dirname, "../../..");
/** Before the tables of the newest version. */
const OLD_HEAD = 80;

function folderFor(context) {
  const made = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-trial-"));
  const folder = NodeFS.realpathSync.native(made);
  context.after(() =>
    NodeFS.rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 }),
  );
  return folder;
}

function smallHome(folder) {
  const userdata = NodePath.join(folder, "userdata");
  NodeFS.mkdirSync(userdata, { recursive: true });
  const file = NodePath.join(userdata, "statev2.sqlite");
  const database = new NodeSqlite.DatabaseSync(file);
  database.exec("PRAGMA journal_mode = WAL; CREATE TABLE kept (word); INSERT INTO kept VALUES (1)");
  return { file, database };
}

/** Every file below `folder` with what it holds and when it was written. */
function contentsOf(folder) {
  const files = NodeFS.readdirSync(folder, { recursive: true, withFileTypes: true });
  return files
    .filter((entry) => entry.isFile())
    .map((entry) => {
      const path = NodePath.join(entry.parentPath, entry.name);
      const hash = NodeCrypto.createHash("sha256").update(NodeFS.readFileSync(path));
      return `${path} ${hash.digest("hex")} ${NodeFS.statSync(path, { bigint: true }).mtimeNs}`;
    })
    .toSorted();
}

NodeTest.test("refuses a target that could hurt the source or a home in use", (context) => {
  const folder = folderFor(context);
  const source = NodePath.join(folder, "source");
  smallHome(source).database.close();
  const account = NodePath.join(folder, "account");
  for (const name of [".ortres", ".t3"]) {
    NodeFS.mkdirSync(NodePath.join(account, name), { recursive: true });
  }
  const link = (name, to) => {
    const path = NodePath.join(folder, name);
    NodeFS.symlinkSync(to, path, "junction");
    return path;
  };
  const full = NodePath.join(folder, "full");
  NodeFS.mkdirSync(full);
  NodeFS.writeFileSync(NodePath.join(full, "file"), "");
  const check = (target, from = source) => checkFolders({ source: from, target, homes: [account] });

  const toSource = link("to-source", source);
  const refused = {
    "the source": source,
    "inside the source": NodePath.join(source, "new", "deep"),
    "around the source": folder,
    "inside the source by a link": NodePath.join(toSource, "new"),
    "a home in use": NodePath.join(account, ".ortres"),
    "a new folder in a home in use": NodePath.join(account, ".t3", "new"),
    "around a home in use": account,
    "a home in use by a link": link("to-live", NodePath.join(account, ".ortres")),
    "below a link to nothing": NodePath.join(
      link("to-nothing", NodePath.join(folder, "gone")),
      "a",
    ),
    "a folder with a file": full,
    "a file": NodePath.join(full, "file"),
  };
  for (const [name, target] of Object.entries(refused)) {
    NodeAssert.throws(() => check(target), Refusal, name);
  }
  // The source named by a link is the same source.
  NodeAssert.throws(() => check(NodePath.join(source, "new"), toSource), Refusal);
  NodeAssert.throws(() => check(NodePath.join(folder, "new"), full), /no userdata/);

  const target = NodePath.join(folder, "new");
  NodeAssert.deepEqual(check(target, toSource), { source, target });
  NodeAssert.equal(isWithin(source, `${source}-beside`), false);
  NodeAssert.equal(isWithin(source, NodePath.join(source, "..name")), true);
});

NodeTest.test("refuses the home folders of this account without being told of them", (context) => {
  const folder = folderFor(context);
  const source = NodePath.join(folder, "source");
  smallHome(source).database.close();
  for (const name of [".ortres", ".t3"]) {
    const target = NodePath.join(NodeOS.homedir(), name, "trial-test-never-made");
    NodeAssert.throws(() => checkFolders({ source, target }), Refusal);
    NodeAssert.equal(NodeFS.existsSync(target), false);
  }
});

NodeTest.test(
  "copies a database in use with what is only in its log, and leaves both as they are",
  async (context) => {
    const folder = folderFor(context);
    const { file, database } = smallHome(NodePath.join(folder, "source"));
    const before = [file, `${file}-wal`].map((path) => NodeFS.readFileSync(path));
    const copy = NodePath.join(folder, "copy.sqlite");
    try {
      await backupDatabase(file, copy);
      const after = [file, `${file}-wal`].map((path) => NodeFS.readFileSync(path));
      NodeAssert.deepEqual(after, before);
    } finally {
      database.close();
    }
    const copied = new NodeSqlite.DatabaseSync(copy, { readOnly: true });
    NodeAssert.equal(copied.prepare("SELECT count(*) AS count FROM kept").get().count, 1);
    copied.close();
  },
);

NodeTest.test("refuses a log that no server looks after", async (context) => {
  const folder = folderFor(context);
  const { file, database } = smallHome(NodePath.join(folder, "source"));
  database.close();
  NodeFS.writeFileSync(`${file}-wal`, "left");
  await NodeAssert.rejects(backupDatabase(file, NodePath.join(folder, "copy.sqlite")), Refusal);
});

NodeTest.test("the settings of a copy start nothing and hold no key", () => {
  const held = heldSettings({
    providers: { codex: { apiKey: "Secret" } },
    providerInstances: {
      codex: { driver: "codex", enabled: true, environment: { KEY: "Secret" } },
      broken: "Secret",
    },
    guestSharingEnabled: true,
    projectSettingsOverrides: { one: { defaultAutoPull: true, sidebarWidth: 3 } },
    sidebarWidth: 4,
  });
  NodeAssert.deepEqual(held.providerInstances, { codex: { driver: "codex", enabled: false } });
  NodeAssert.deepEqual(held.projectSettingsOverrides, { one: { sidebarWidth: 3 } });
  NodeAssert.equal(held.guestSharingEnabled, false);
  NodeAssert.equal(held.sidebarWidth, 4);
  NodeAssert.doesNotMatch(JSON.stringify(held), /Secret/);
  NodeAssert.throws(() => heldSettings([]), Refusal);
});

NodeTest.test("a server of the trial finds no home folder or key of the account", (context) => {
  const folder = folderFor(context);
  process.env.TRIAL_TEST_API_KEY = "Secret";
  context.after(() => delete process.env.TRIAL_TEST_API_KEY);
  const held = heldEnvironment(folder);
  NodeAssert.ok(Object.hasOwn(held, "TRIAL_TEST_API_KEY"));
  NodeAssert.equal(held.TRIAL_TEST_API_KEY, undefined);
  for (const name of ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"]) {
    NodeAssert.ok(isWithin(folder, held[name]), name);
  }
});

NodeTest.test("tries Node on the copy of an older home", async (context) => {
  const folder = folderFor(context);
  const made = await makeHome({
    repoRoot: REPO_ROOT,
    folder: NodePath.join(folder, "made"),
    head: OLD_HEAD,
  });
  const before = contentsOf(NodePath.join(folder, "made"));
  const target = NodePath.join(folder, "target");
  const report = await trial({ source: made.home, target, idle: 0, withSecrets: true });

  // The projects, their worktrees and the note of each start of the agent are in there too.
  NodeAssert.deepEqual(contentsOf(NodePath.join(folder, "made")), before);
  NodeAssert.equal(report.ok, true, JSON.stringify(report));
  NodeAssert.equal(report.source.migration, OLD_HEAD);
  const { node } = report.servers;
  NodeAssert.ok(node.upgrade.to > OLD_HEAD);
  NodeAssert.ok(node.secrets.leftOut >= 3);
  NodeAssert.equal(report.heldBack.schedules, 1);
  NodeAssert.equal(report.heldBack.effects, 1);
  NodeAssert.equal(report.heldBack.peerLinks, 1);

  const written = NodeFS.readFileSync(NodePath.join(target, "report.json"), "utf8");
  NodeAssert.doesNotMatch(written, /Secret|Task \d|[\\/]/);
  NodeAssert.deepEqual(NodeFS.readdirSync(target), ["report.json"]);
});
