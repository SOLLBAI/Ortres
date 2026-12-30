// @effect-diagnostics nodeBuiltinImport:off -- the helper is a program on its own, without Effect services.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";

import { buildJsHelper } from "./build-js-helper.ts";

/** Outside the repository, so that nothing is found in the repository's own node_modules. */
let outDir: string;
let helper: string;

// oxlint-disable-next-line t3code/no-test-timeout-or-unreasoned-skip -- CPU-bound bundle of two SDKs, not a hidden wait.
beforeAll(async () => {
  outDir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-js-helper-"));
  helper = await buildJsHelper({ outDir });
}, 60_000);
afterAll(() => NodeFS.rmSync(outDir, { recursive: true, force: true }));

const run = (worker: string) =>
  NodeChildProcess.spawnSync(process.execPath, [helper, worker], {
    input: '{"id":1,"type":"close"}\n',
    encoding: "utf8",
  });

describe("ortres-js-helper.mjs", () => {
  it.each(["cursor", "muse"])("hosts the %s SDK and shuts down cleanly on close", (worker) => {
    const { status, stdout } = run(worker);
    expect(status).toBe(0);
    expect(JSON.parse(stdout)).toEqual({ type: "response", id: 1, ok: true, result: null });
  });

  it("refuses a worker it does not have", () => {
    expect(run("codex")).toMatchObject({ status: 2, stdout: "" });
  });

  it("finds the Cursor SDK and all its dependencies beside itself", () => {
    const fromHelper = NodeModule.createRequire(helper);
    expect(fromHelper.resolve("@cursor/sdk").startsWith(NodeFS.realpathSync(outDir))).toBe(true);
    const { status, stdout, stderr } = NodeChildProcess.spawnSync(
      process.execPath,
      [
        "--eval",
        `const load = require("node:module").createRequire(process.argv[1]);
         console.log(typeof load("@cursor/sdk").Agent.create);
         console.log(typeof load("@cursor/sdk/sqlite").SqliteLocalAgentStore.open);`,
        helper,
      ],
      { encoding: "utf8" },
    );
    expect(stderr).toBe("");
    expect(status).toBe(0);
    expect(stdout.trim().split(/\s+/)).toEqual(["function", "function"]);
  });
});
