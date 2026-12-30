// @effect-diagnostics nodeBuiltinImport:off -- the helper is a program on its own, without Effect services.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as HostProcess from "@ortres/shared/HostProcess";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";

import { buildJsHelper } from "./build-js-helper.ts";

/** Outside the repository, so that nothing is found in the repository's own node_modules. */
let outDir: string;
let helper: string;

// oxlint-disable-next-line t3code/no-test-timeout-or-unreasoned-skip -- CPU-bound bundle of two SDKs, not a hidden wait.
beforeAll(async () => {
  outDir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-js-helper-"));
  helper = await buildJsHelper({
    outDir,
    speechPlatform: `${HostProcess.Platform.defaultValue()}-${HostProcess.Architecture.defaultValue()}`,
  });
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

  it("loads a workflow file and runs a pass of its code", async () => {
    const file = NodePath.join(outDir, "greet.ts");
    NodeFS.writeFileSync(
      file,
      `console.log("printed by the file");
       T3.workflow("greet", { version: 1, payload: Schema.Struct({ who: Schema.String }) }, (input) =>
         T3.step("say", { returns: Schema.String }, Effect.succeed("hi " + input.who)));`,
    );
    const child = NodeChildProcess.spawn(process.execPath, [helper, "workflows"]);
    const send = (message: object) => child.stdin.write(`${JSON.stringify(message)}\n`);
    child.stderr.resume();
    const seen: Array<unknown> = [];
    const steps = new Map<string, number>();
    const job = (id: string, kind: string, payload: object) =>
      send({ id: 2, tag: "workflowJob", payload: { id, kind, payload } });
    send({ id: 1, tag: "workflowLoad", payload: { module: file, load: 7 } });
    for await (const line of NodeReadline.createInterface({ input: child.stdout })) {
      const message = JSON.parse(line);
      if (message.answer === 1) {
        seen.push(message.value.definitions[0].id);
        job("body", "body", {
          pass: "p",
          definition: "definition-7-1",
          runId: "r",
          payload: { idempotencyKey: "k", input: { who: "you" } },
        });
      } else if (message.tag === "journal") {
        const id = `step ${message.id}`;
        steps.set(id, message.id);
        job(id, "activity", { pass: "p", name: message.payload.args.name });
      } else if (message.tag === "store") {
        send({ answer: message.id, value: { value: 1 } });
      } else if (message.tag === "jobDone") {
        const { id, answer } = message.payload;
        send({ answer: message.id, value: null });
        if (steps.has(id)) send({ answer: steps.get(id), value: answer });
        else {
          seen.push(answer);
          child.stdin.end();
        }
      }
    }
    expect(seen).toEqual(["definition-7-1", { value: { outcome: "completed", value: "hi you" } }]);
  });

  it("does not pass on what let Electron run it", () => {
    const file = NodePath.join(outDir, "environment.ts");
    NodeFS.writeFileSync(
      file,
      `console.log("seen", process.env.ELECTRON_RUN_AS_NODE, process.env.ORTRES_FALLBACK_NODE_PATH);`,
    );
    const load = { id: 1, tag: "workflowLoad", payload: { module: file, load: 1 } };
    const child = NodeChildProcess.spawn(process.execPath, [helper, "workflows"], {
      env: {
        ...process.env,
        ELECTRON_RUN_AS_NODE: "1",
        ORTRES_FALLBACK_NODE_PATH: "/app/Ortres",
      },
    });
    let printed = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => (printed += chunk));
    // The answer comes after the file ran; the helper ends with its input.
    child.stdout.once("data", () => child.stdin.end());
    child.stdin.write(`${JSON.stringify(load)}\n`);
    return new Promise<void>((resolve) => child.once("close", () => resolve())).then(() =>
      expect(printed).toContain("seen undefined undefined"),
    );
  });

  it("refuses a worker it does not have", () => {
    expect(run("codex")).toMatchObject({ status: 2, stdout: "" });
  });

  it("finds the engine for speech beside itself", () => {
    const { status, stdout, stderr } = NodeChildProcess.spawnSync(
      process.execPath,
      [helper, "speech", "discover"],
      { encoding: "utf8" },
    );
    expect(stderr).not.toContain("Error");
    expect(status).toBe(0);
    expect(JSON.parse(stdout)).toBeInstanceOf(Array);
  });

  it("writes a recording down over lines of JSON until its input ends", async () => {
    const engine = `export const TranscribeModel = { load: async () => ({
      backend: "CPU",
      capabilities: { supportsStreaming: false, maxAudioMs: 0, languages: ["en"] },
      supports: () => false,
      transcribe: async (pcm, options) => ({ text: [...pcm, options.language].join(" ") }),
    }) };`;
    const moduleUrl = `data:text/javascript,${encodeURIComponent(engine)}`;
    const child = NodeChildProcess.spawn(process.execPath, [helper, "speech", "model"], {
      stdio: ["pipe", "pipe", "inherit"],
    });
    const exited = new Promise((resolve) => child.once("exit", resolve));
    const replies = NodeReadline.createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const ask = async (message: object) => {
      child.stdin.write(`${JSON.stringify(message)}\n`);
      return JSON.parse((await replies.next()).value ?? "null") as object;
    };
    expect(
      await ask({ kind: "load", path: "unused.gguf", moduleUrl, acceleration: "auto" }),
    ).toMatchObject({ ok: true, backend: "CPU", languages: ["en"], supportsStreaming: false });
    const pcm = Buffer.from(new Float32Array([0.25, -0.5]).buffer).toString("base64");
    const options = { timestamps: "none", language: "en" };
    expect(await ask({ kind: "transcribe", pcm, options, filterSilence: false })).toEqual({
      type: "t3-speech-reply",
      ok: true,
      text: "0.25 -0.5 en",
    });
    child.stdin.end();
    await exited;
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
