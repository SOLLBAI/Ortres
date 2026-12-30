// @effect-diagnostics nodeBuiltinImport:off processEnvInEffect:off
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { it } from "@effect/vitest";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";
import { describe, expect } from "vite-plus/test";
import { openOrtresd, type OrtresdError, ortresdPath } from "./ortresd.ts";

/** A stand-in that speaks the protocol: `echo` answers its input, `world` asks first. */
const FAKE = `#!${process.execPath}
const answers = new Map();
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const message = JSON.parse(line);
  const write = (value) => process.stdout.write(JSON.stringify(value) + "\\n");
  if (message.reply !== undefined) {
    const id = answers.get(message.reply);
    write({ id, result: "error" in message ? { error: message.error } : { result: message.result } });
  } else if (message.op === "echo") write({ id: message.id, result: message.input });
  else if (message.op === "die") process.exit(3);
  else if (message.op === "world") {
    answers.set(message.id, message.id);
    write({ id: message.id, ask: { call: message.id, method: "read", payload: message.input } });
  } else write({ id: message.id, error: "unknown op: " + message.op });
});
`;

const withFake = <A>(effect: Effect.Effect<A, OrtresdError, Scope.Scope>) =>
  Effect.acquireUseRelease(
    Effect.sync(() => {
      const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-fake-"));
      const path = NodePath.join(directory, "ortresd");
      NodeFS.writeFileSync(path, FAKE, { mode: 0o755 });
      const previous = process.env.ORTRES_ORTRESD_PATH;
      process.env.ORTRES_ORTRESD_PATH = path;
      return { directory, previous };
    }),
    () => Effect.scoped(effect),
    ({ directory, previous }) =>
      Effect.sync(() => {
        if (previous === undefined) delete process.env.ORTRES_ORTRESD_PATH;
        else process.env.ORTRES_ORTRESD_PATH = previous;
        NodeFS.rmSync(directory, { recursive: true, force: true });
      }),
  );

// The stand-in is a script with a shebang line, which Windows does not run.
describe.skipIf(HostProcess.Platform.defaultValue() === "win32")("ortresd client", () => {
  it.live("matches answers to requests that run at once", () =>
    withFake(
      Effect.gen(function* () {
        const ortresd = yield* openOrtresd();
        const requests = [ortresd.ask("echo", 1), ortresd.ask("echo", 2)];
        const results = yield* Effect.all(requests, {
          concurrency: "unbounded",
        });
        expect(results).toEqual([1, 2]);
      }),
    ),
  );

  it.live("sends an ask's result and its failure back", () =>
    withFake(
      Effect.gen(function* () {
        const ortresd = yield* openOrtresd();
        expect(
          yield* ortresd.ask("world", "a", (method, payload) =>
            Effect.succeed({ method, payload }),
          ),
        ).toEqual({ result: { method: "read", payload: "a" } });
        expect(yield* ortresd.ask("world", "b", () => Effect.fail({ _tag: "Gone" }))).toEqual({
          error: { _tag: "Gone" },
        });
      }),
    ),
  );

  it.live("fails on an error answer, a defect in the world, and an ended process", () =>
    withFake(
      Effect.gen(function* () {
        const ortresd = yield* openOrtresd();
        const reason = (effect: Effect.Effect<unknown, OrtresdError>) =>
          effect.pipe(
            Effect.match({
              onFailure: (error) => error.reason,
              onSuccess: () => "succeeded",
            }),
          );
        expect(yield* reason(ortresd.ask("nothing", {}))).toBe("unknown op: nothing");
        expect(yield* reason(ortresd.ask("world", {}, () => Effect.die("boom")))).toContain("boom");
        expect(yield* reason(ortresd.ask("die", {}))).toContain("ended with 3");
        expect(yield* reason(ortresd.ask("echo", 1))).toContain("ended with 3");
      }),
    ),
  );
});

describe.skipIf(ortresdPath() === undefined)("ortresd model-text", () => {
  it.live("answers with the server's own text", () =>
    Effect.gen(function* () {
      const ortresd = yield* openOrtresd();
      expect(yield* ortresd.ask("taskPrompt", { task: "Do it.", role: "review" })).toBe(
        "Act as the review sub-agent for this task.\n\nDo it.",
      );
    }).pipe(Effect.scoped),
  );
});
