import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as HostProcess from "@ortres/shared/HostProcess";

import { spawnAndCollect } from "@ortres/provider-core/server/snapshotProbe";
import * as ChildProcess from "effect/process/ChildProcess";

import { runClaudeHistoryOperation } from "./claudeHistoryWorker.ts";

const SESSION_ID = "aaaaaaaa-0000-4000-8000-000000000000";
const AGENT_ID = "a1b2c3";
const encodeJson = Schema.encodeSync(Schema.fromJsonString(Schema.Unknown));
const decodeJson = Schema.decodeSync(Schema.fromJsonString(Schema.Unknown));

const runWorker = Effect.fn("runWorker")(function* (
  method: string,
  options: unknown,
  configDir: string,
) {
  const path = yield* Path.Path;
  const executable = yield* HostProcess.ExecutablePath;
  const result = yield* spawnAndCollect(
    executable,
    ChildProcess.make(
      executable,
      [
        "--experimental-strip-types",
        path.join(import.meta.dirname, "claude-history-worker.ts"),
        method,
        SESSION_ID,
        encodeJson(options),
      ],
      { env: { CLAUDE_CONFIG_DIR: configDir }, extendEnv: true },
    ),
  );
  assert.equal(result.code, 0, result.stderr);
  return decodeJson(result.stdout);
});

describe("claudeHistoryWorker", () => {
  it.effect("reads the settings of the given sources", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fileSystem.makeTempDirectoryScoped({ prefix: "claude-worker-" });
      const repo = path.join(root, "repo");
      yield* fileSystem.makeDirectory(path.join(repo, ".claude"), { recursive: true });
      yield* fileSystem.writeFileString(
        path.join(root, "settings.json"),
        encodeJson({ model: "opus", cleanupPeriodDays: 7 }),
      );
      yield* fileSystem.writeFileString(
        path.join(repo, ".claude", "settings.json"),
        encodeJson({ model: "haiku" }),
      );
      const read = (settingSources: ReadonlyArray<string>) =>
        runWorker("resolveSettings", { cwd: repo, settingSources }, root);

      const both = yield* read(["user", "project"]);
      assert.deepNestedInclude(both, {
        "effective.model": "haiku",
        "effective.cleanupPeriodDays": 7,
      });
      const project = yield* read(["project"]);
      assert.deepNestedInclude(project, { "effective.model": "haiku" });
      assert.notNestedProperty(project, "effective.cleanupPeriodDays");
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.effect("reads the messages of one subagent", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fileSystem.makeTempDirectoryScoped({ prefix: "claude-worker-" });
      const project = path.join(root, "projects", "-repo");
      const agents = path.join(project, SESSION_ID, "subagents");
      yield* fileSystem.makeDirectory(agents, { recursive: true });
      const entry = (
        uuid: string,
        parentUuid: string | null,
        message: Record<string, unknown>,
      ) => ({
        type: message["role"],
        uuid,
        parentUuid,
        sessionId: SESSION_ID,
        agentId: AGENT_ID,
        isSidechain: true,
        cwd: "/repo",
        timestamp: "2026-10-01T00:00:00.000Z",
        message,
      });
      yield* fileSystem.writeFileString(
        path.join(project, `${SESSION_ID}.jsonl`),
        encodeJson({
          ...entry("aaaaaaaa-0000-4000-8000-000000000009", null, { role: "user", content: "hi" }),
          isSidechain: false,
        }),
      );
      yield* fileSystem.writeFileString(
        path.join(agents, `agent-${AGENT_ID}.jsonl`),
        [
          entry("aaaaaaaa-0000-4000-8000-000000000001", null, {
            role: "user",
            content: "look",
          }),
          entry("aaaaaaaa-0000-4000-8000-000000000002", "aaaaaaaa-0000-4000-8000-000000000001", {
            role: "assistant",
            model: "claude-haiku-4-5",
            content: [{ type: "text", text: "ok" }],
          }),
        ]
          .map((line) => encodeJson(line))
          .join("\n"),
      );
      const messages = yield* runWorker("getSubagentMessages", { agentId: AGENT_ID }, root);
      assert.lengthOf(messages as ReadonlyArray<unknown>, 2);
      assert.nestedPropertyVal(messages, "[0].type", "user");
      assert.nestedPropertyVal(messages, "[1].message.model", "claude-haiku-4-5");
      const first = yield* runWorker("getSubagentMessages", { agentId: AGENT_ID, limit: 1 }, root);
      assert.lengthOf(first as ReadonlyArray<unknown>, 1);
      assert.nestedPropertyVal(first, "[0].type", "user");
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );

  it.effect("answers in the server's process as the worker does", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const root = yield* fileSystem.makeTempDirectoryScoped({ prefix: "claude-worker-" });
      const repo = path.join(root, "repo");
      const project = path.join(root, "projects", "-repo");
      const agents = path.join(project, SESSION_ID, "subagents");
      yield* fileSystem.makeDirectory(agents, { recursive: true });
      yield* fileSystem.makeDirectory(path.join(repo, ".claude"), { recursive: true });
      yield* fileSystem.writeFileString(
        path.join(root, "settings.json"),
        encodeJson({ model: "opus", env: { ANTHROPIC_MODEL: "x" } }),
      );
      yield* fileSystem.writeFileString(
        path.join(repo, ".claude", "settings.local.json"),
        encodeJson({ permissions: { disableBypassPermissionsMode: "disable" } }),
      );
      const message = {
        type: "user",
        uuid: "aaaaaaaa-0000-4000-8000-000000000001",
        parentUuid: null,
        sessionId: SESSION_ID,
        isSidechain: false,
        cwd: "/repo",
        timestamp: "2026-10-01T00:00:00.000Z",
        message: { role: "user", content: "hi" },
      };
      yield* fileSystem.writeFileString(
        path.join(project, `${SESSION_ID}.jsonl`),
        encodeJson(message),
      );
      yield* fileSystem.writeFileString(
        path.join(agents, `agent-${AGENT_ID}.jsonl`),
        encodeJson({ ...message, isSidechain: true, agentId: AGENT_ID }),
      );
      const previous = process.env["CLAUDE_CONFIG_DIR"];
      yield* Effect.acquireRelease(
        Effect.sync(() => {
          process.env["CLAUDE_CONFIG_DIR"] = root;
        }),
        () =>
          Effect.sync(() => {
            if (previous === undefined) delete process.env["CLAUDE_CONFIG_DIR"];
            else process.env["CLAUDE_CONFIG_DIR"] = previous;
          }),
      );
      const inProcess = (method: string, options: unknown) =>
        Effect.promise(() =>
          runClaudeHistoryOperation(method, SESSION_ID, encodeJson(options)),
        ).pipe(Effect.map((result) => decodeJson(encodeJson(result))));

      for (const [method, options] of [
        ["resolveSettings", { cwd: repo, settingSources: ["user", "project", "local"] }],
        ["resolveSettings", { cwd: repo, settingSources: ["local"] }],
        [
          "resolveSettings",
          { settingSources: ["user"], serverManagedSettings: { model: "sonnet" } },
        ],
        ["getSubagentMessages", { agentId: AGENT_ID, dir: "/repo" }],
        ["getSubagentMessages", { agentId: "unknown", limit: 1 }],
      ] as const) {
        const here = yield* inProcess(method, options);
        assert.deepStrictEqual(here, yield* runWorker(method, options, root));
      }

      // Both forks copy the one message under a new id.
      for (const forked of [
        yield* inProcess("forkSession", { dir: "/repo" }),
        yield* runWorker("forkSession", { dir: "/repo" }, root),
      ]) {
        const { sessionId, headMessageId } = forked as Record<string, string>;
        const copy = yield* fileSystem.readFileString(path.join(project, `${sessionId}.jsonl`));
        assert.include(copy, `"uuid":"${headMessageId}"`);
      }
    }).pipe(Effect.scoped, Effect.provide(NodeServices.layer)),
  );
});
