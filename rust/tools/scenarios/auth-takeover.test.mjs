import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeTest from "node:test";

import { assertSignInTaken, isSignInTaken } from "./harness.mjs";

NodeTest.test("only the lock that ortresd holds counts as its taking sign-in over", (context) => {
  const home = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-scenarios-lock-"));
  const file = NodePath.join(home, "userdata", "auth-owner.sqlite");
  NodeFS.mkdirSync(NodePath.dirname(file));
  const open = [];
  const connect = () => {
    const db = new NodeSqlite.DatabaseSync(file);
    open.push(db);
    return db;
  };
  context.after(() => {
    for (const db of open) db.close();
    NodeFS.rmSync(home, { recursive: true, force: true });
  });

  NodeAssert.equal(isSignInTaken(home), false);
  NodeAssert.equal(NodeFS.existsSync(file), false);

  // As a `t3` command holds it, beside a server that signs clients in with Node.
  const command = connect();
  command.exec("BEGIN; SELECT * FROM sqlite_schema;");
  NodeAssert.equal(isSignInTaken(home), false);
  const logs = 'x\nORTRES_RUST_AUTH has no effect, so Node signs in: "why"\ny';
  NodeAssert.throws(
    () => assertSignInTaken(home, logs),
    /did not take over sign-in: ORTRES_RUST_AUTH has no effect, so Node signs in/,
  );
  command.exec("COMMIT");

  const ortresd = connect();
  ortresd.exec("BEGIN EXCLUSIVE");
  NodeAssert.equal(isSignInTaken(home), true);
  assertSignInTaken(home, "");
  // What an ortresd that ended leaves behind.
  ortresd.exec("ROLLBACK");
  NodeAssert.equal(isSignInTaken(home), false);
});
