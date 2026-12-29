import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeTest from "node:test";

import { mappingsOf, withoutAgents } from "./memory.mjs";
import { isNodeServer, nodeServers, witnessNode } from "./node-witness.mjs";
import { threadRefusals } from "./thread-tables.mjs";
import { gaps, judge, WITHOUT_NODE_STATES } from "./without-node-states.mjs";

NodeTest.test("a Node server is told from an agent that is a Node program", () => {
  for (const name of [
    "/usr/bin/node apps/server/src/bin.ts --port 1",
    "node /repo/apps/server/dist/bin.mjs",
    "node.exe: node apps/server/src/bin.ts",
    'node.exe: "C:\\Program Files\\nodejs\\node.exe" C:\\repo\\apps\\server\\dist\\CursorAgentSdkWorker.mjs',
    "/usr/bin/node /usr/lib/node_modules/ortres/dist/bin.mjs serve",
  ]) {
    NodeAssert.equal(isNodeServer(name), true, name);
  }
  for (const name of [
    "/repo/rust/target/debug/ortresd --without-node --base-dir /tmp/x",
    "/usr/bin/node /repo/apps/server/scripts/dev-replay-agent.ts",
    "/usr/bin/node /repo/rust/tools/scenarios/fake-codex.mjs /tmp/x app-server",
    'node.exe: "C:\\nodejs\\node.exe" C:\\t\\node_modules\\@anthropic-ai\\claude-code\\cli.js',
    "git diff -- apps/server/src/bin.ts",
  ]) {
    NodeAssert.equal(isNodeServer(name), false, name);
  }
});

NodeTest.test("a Node server that has ended is still found", (context) => {
  const tmp = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-scenarios-witness-"));
  context.after(() => NodeFS.rmSync(tmp, { recursive: true, force: true }));
  const { NODE_OPTIONS, SCENARIO_NODE_STARTS } = witnessNode(tmp, {
    NODE_OPTIONS: "--trace-uncaught",
  });
  NodeAssert.match(NODE_OPTIONS, /^--import=file:\S+note-node\.mjs --trace-uncaught$/);
  NodeAssert.deepEqual(nodeServers(tmp, []), []);
  const note = (...args) =>
    NodeFS.appendFileSync(SCENARIO_NODE_STARTS, `${JSON.stringify({ pid: 7, args })}\n`);
  note("/repo/rust/tools/scenarios/fake-codex.mjs", "/repo/apps/server/src/bin.ts");
  note();
  NodeAssert.deepEqual(nodeServers(tmp, []), []);
  note("/repo/apps/server/src/bin.ts", "serve");
  NodeAssert.deepEqual(nodeServers(tmp, []), ["7: node /repo/apps/server/src/bin.ts serve"]);
});

NodeTest.test("an expected failure counts only when it fails as expected", () => {
  const line = { state: "expected to fail", why: "no SDK", how: /no driver/ };
  NodeAssert.equal(judge(line, ["Error: no driver for it"]).ok, true);
  NodeAssert.equal(judge(line, ["Error: timed out"]).ok, false);
  NodeAssert.equal(judge(line, []).ok, false);
  NodeAssert.equal(judge({ state: "runs" }, []).ok, true);
  NodeAssert.equal(judge({ state: "runs" }, ["Error: no driver"]).ok, false);
  const names = Object.keys(WITHOUT_NODE_STATES);
  NodeAssert.deepEqual(gaps(names), []);
  NodeAssert.equal(gaps([...names.slice(1), "new-flow"]).length, 2);
});

NodeTest.test("the threads tell what they could not do without Node", (context) => {
  const home = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-scenarios-refusals-"));
  context.after(() => NodeFS.rmSync(home, { recursive: true, force: true }));
  NodeAssert.deepEqual(threadRefusals(home, 0), []);
  NodeFS.mkdirSync(NodePath.join(home, "userdata"));
  const database = new NodeSqlite.DatabaseSync(NodePath.join(home, "userdata", "statev2.sqlite"));
  database.exec(`
    CREATE TABLE orchestration_events (occurred_at TEXT, payload_json TEXT);
    CREATE TABLE orchestration_v2_effect_outbox (updated_at TEXT, last_error TEXT);
  `);
  const event = database.prepare("INSERT INTO orchestration_events VALUES (?, ?)");
  event.run("2030-01-01T00:00:00.000Z", '{"a":"It cannot run X without Node yet."}');
  event.run(
    "2030-01-02T00:00:00.000Z",
    '{"a":"fine","b":"Driver \'y\' is not registered in this build."}',
  );
  const effect = database.prepare("INSERT INTO orchestration_v2_effect_outbox VALUES (?, ?)");
  effect.run("2030-01-02T00:00:00.000Z", null);
  effect.run("2030-01-02T00:00:00.000Z", "No Z without Node");
  database.close();
  NodeAssert.deepEqual(threadRefusals(home, Date.parse("2030-01-02")), [
    "Driver 'y' is not registered in this build.",
    "No Z without Node",
  ]);
});

NodeTest.test("the mapped memory is split by what is mapped", () => {
  const mapping = (header, resident, anonymous) =>
    `${header}\nSize: 9000 kB\nRss: ${resident} kB\nPss: 1 kB\nAnonymous: ${anonymous} kB\nVmFlags: rd mr`;
  const smaps = [
    mapping("55d0-55d1 r-xp 00001000 08:01 12                         /r/my ortresd", 100, 0),
    mapping("55d1-55d2 r--p 00001000 08:01 12                         /r/my ortresd", 20, 20),
    mapping("55d2-55d3 rw-p 00000000 00:00 0                          [heap]", 30, 30),
    mapping("7f00-7f01 rw-p 00000000 00:00 0 ", 4, 4),
    mapping("7f01-7f02 r-xp 00000000 08:01 13                         /lib/libc.so.6", 5, 0),
    mapping("7f02-7f03 rw-p 00000000 00:00 0                          [stack]", 6, 6),
  ].join("\n");
  NodeAssert.deepEqual(mappingsOf(smaps, "/r/my ortresd"), {
    "the program": { resident: 120, written: 20 },
    heap: { resident: 30, written: 30 },
    "other anonymous": { resident: 4, written: 4 },
    "other files": { resident: 5, written: 0 },
    stack: { resident: 6, written: 6 },
  });
});

NodeTest.test("the memory of Ortres leaves the agents and what they started out", () => {
  const processes = [
    { pid: 1, parent: 0, name: "/r/ortresd --without-node --base-dir /tmp/s/home" },
    { pid: 2, parent: 1, name: "/bin/sh /tmp/s/codex/bin/codex app-server" },
    { pid: 3, parent: 2, name: "/usr/bin/node something" },
    { pid: 4, parent: 1, name: "node /r/rust/tools/scenarios/fake-claude.mjs" },
    { pid: 5, parent: 1, name: "/r/ortresd helper" },
  ];
  NodeAssert.deepEqual(
    withoutAgents({ root: 1, processes }, "/tmp/s").map(({ pid }) => pid),
    [1, 5],
  );
});
