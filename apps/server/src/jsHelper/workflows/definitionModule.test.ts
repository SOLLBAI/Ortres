import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import { loadDefinitions } from "./definitionModule.ts";

const greet = (says: string) => `const { workflow } = T3;
workflow("greet", { version: 1, payload: Schema.Struct({}), returns: Schema.String }, () =>
  Effect.succeed(${JSON.stringify(says)}),
);
`;

const setup = Effect.fn("setup")(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const directory = yield* fileSystem.makeTempDirectoryScoped({ prefix: "ortres-workflows-" });
  return { fileSystem, at: (name: string) => path.join(directory, name) };
});

it.effect("a file that never finishes loading is given up on, and later files still load", () =>
  Effect.gen(function* () {
    const { at, fileSystem } = yield* setup();
    yield* fileSystem.writeFileString(at("stuck.ts"), "await new Promise(() => {});\n");
    yield* fileSystem.writeFileString(at("greet.ts"), greet("hi"));
    const stuck = yield* loadDefinitions(at("stuck.ts"), 0, 50).pipe(Effect.flip);
    assert.include(String(stuck.cause), "did not finish loading");
    const loaded = yield* loadDefinitions(at("greet.ts"));
    assert.deepStrictEqual(
      loaded.map((definition) => definition.name),
      ["greet"],
    );
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);

it.effect("a file loads whatever kinds its asks name, and only a malformed `asks` is refused", () =>
  Effect.gen(function* () {
    const { at, fileSystem } = yield* setup();
    const sorter = (asks: string) => `const { workflow, ask } = T3;
workflow("sorter", { version: 1, payload: Schema.Struct({})${asks} }, () =>
  ask("sort", { kind: "feture", title: "Which way?", choices: ["Yes", "No"] }),
);
`;
    // A kind the workflow does not declare, and one on a workflow that declares none.
    for (const asks of [', asks: { feature: "Feature wanted?" }', ""]) {
      yield* fileSystem.writeFileString(at("sorter.ts"), sorter(asks));
      const loaded = yield* loadDefinitions(at("sorter.ts"), asks.length);
      assert.deepStrictEqual(
        loaded.map((definition) => Object.keys(definition.asks)),
        [asks === "" ? [] : ["feature"]],
      );
    }
    yield* fileSystem.writeFileString(at("sorter.ts"), sorter(', asks: { feature: "" }'));
    const refused = yield* loadDefinitions(at("sorter.ts"), 1).pipe(Effect.flip);
    assert.include(String(refused.cause), 'asks gives the kind "feature" no label');
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);

it.effect("a file given up on registers nothing into the file that loads after it", () =>
  Effect.gen(function* () {
    const { at, fileSystem } = yield* setup();
    yield* fileSystem.writeFileString(
      at("slow.ts"),
      'await new Promise((resolve) => { globalThis.t3TestResume = resolve; });\nT3.workflow("slow", { version: 1, payload: Schema.Struct({}) }, () => Effect.void);\n',
    );
    // The second file goes on loading until the first one's top level has run to its end.
    yield* fileSystem.writeFileString(
      at("next.ts"),
      `${greet("hi")}globalThis.t3TestResume();\nawait new Promise((resolve) => setImmediate(resolve));\n`,
    );
    yield* loadDefinitions(at("slow.ts"), 0, 50).pipe(Effect.flip);
    const loaded = yield* loadDefinitions(at("next.ts"));
    assert.deepStrictEqual(
      loaded.map((definition) => definition.name),
      ["greet"],
    );
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);

// Vitest's module runner loads a file its own way; only Node keeps a CommonJS file by its path.
it.live("a file without imports or exports loads again after it changes", () =>
  Effect.gen(function* () {
    const { at, fileSystem } = yield* setup();
    const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
    yield* fileSystem.writeFileString(at("greet.ts"), greet("hi"));
    const twice = `
      import * as NodeFS from "node:fs";
      import * as NodeServices from "@effect/platform-node/NodeServices";
      import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
      import { loadDefinitions } from ${JSON.stringify(new URL("./definitionModule.ts", import.meta.url).href)};
      const file = process.argv.at(-1);
      const program = Effect.gen(function* () {
        const first = yield* loadDefinitions(file, 1);
        NodeFS.writeFileSync(file, NodeFS.readFileSync(file, "utf8").replace('"hi"', '"hello"'));
        const second = yield* loadDefinitions(file, 2);
        return [first.length, second.length];
      });
      console.log(JSON.stringify(await Effect.runPromise(Effect.provide(program, NodeServices.layer))));
    `;
    const child = yield* spawner.spawn(
      ChildProcess.make(
        process.execPath,
        ["--input-type=module", "--eval", twice, at("greet.ts")],
        { cwd: import.meta.dirname },
      ),
    );
    const [stdout, stderr] = yield* Effect.all(
      [
        child.stdout.pipe(Stream.decodeText(), Stream.mkString),
        child.stderr.pipe(Stream.decodeText(), Stream.mkString),
      ],
      { concurrency: "unbounded" },
    );
    assert.equal(stdout.trim(), "[1,1]", stderr);
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);
