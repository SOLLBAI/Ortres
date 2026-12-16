import * as NodeServices from "@effect/platform-node/NodeServices";
import { it } from "@effect/vitest";
import { DEFAULT_SERVER_SETTINGS, ProviderInstanceId } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as NodeSqlite from "node:sqlite";
import { describe, expect } from "vite-plus/test";

import { kiloUsageReader, parseKiloMessage } from "./kiloUsage.ts";

const assistantMessage = (overrides: Record<string, unknown> = {}) =>
  JSON.stringify({
    id: "message-1",
    role: "assistant",
    modelID: "deepseek/deepseek-v4.1-flash-1017-free",
    providerID: "9",
    tokens: {
      input: 100,
      output: 20,
      reasoning: 5,
      cache: { read: 30, write: 10 },
      total: 165,
    },
    time: { created: 1_700_000_000_000, completed: 1_700_000_001_000 },
    cost: 0,
    ...overrides,
  });

describe("parseKiloMessage", () => {
  it("counts reasoning inside output and reports zero only for free models", () => {
    const record = parseKiloMessage(assistantMessage(), {
      id: "message-1",
      sessionId: "session-1",
    });
    expect(record).toMatchObject({
      provider: "kilo",
      timestampMs: 1_700_000_000_000,
      sessionId: "session-1",
      model: "deepseek/deepseek-v4.1-flash-1017-free",
      reportedCostUsd: 0,
      totals: {
        uncachedInputTokens: 100,
        cachedInputTokens: 30,
        cacheCreationTokens: 10,
        outputTokens: 25,
        reasoningTokens: 5,
      },
      dedupeKey: "kilo:message-1",
    });

    const paid = parseKiloMessage(assistantMessage({ modelID: "deepseek/deepseek-v4.1-flash" }));
    expect(paid?.reportedCostUsd).toBeNull();

    expect(parseKiloMessage(assistantMessage({ role: "user" }))).toBeNull();
  });
});

describe("kiloUsageReader", () => {
  it.effect("reads assistant messages from kilo.db", () =>
    Effect.gen(function* () {
      const fileSystem = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const temp = yield* fileSystem.realPath(
        yield* fileSystem.makeTempDirectoryScoped({ prefix: "kilo-usage-test-" }),
      );
      const root = path.join(temp, "kilo");
      yield* fileSystem.makeDirectory(root, { recursive: true });
      const database = new NodeSqlite.DatabaseSync(path.join(root, "kilo.db"));
      database.exec(
        "CREATE TABLE message (id text primary key, session_id text, time_created integer, time_updated integer, data text)",
      );
      const insert = database.prepare("INSERT INTO message VALUES (?, ?, ?, ?, ?)");
      insert.run(
        "message-1",
        "session-1",
        1_700_000_000_000,
        1_700_000_000_000,
        assistantMessage(),
      );
      insert.run(
        "message-2",
        "session-1",
        1_700_000_100_000,
        1_700_000_100_000,
        assistantMessage({
          id: "message-2",
          modelID: "claude-opus-5.5",
          time: { created: 1_700_000_100_000 },
        }),
      );
      insert.run(
        "message-3",
        "session-1",
        1_700_000_200_000,
        1_700_000_200_000,
        JSON.stringify({ role: "user", text: "hello" }),
      );
      database.close();

      if (kiloUsageReader.kind !== "scan") throw new Error("Expected a Kilo scan reader");
      const sources = yield* kiloUsageReader
        .scan({
          instances: [
            {
              instanceId: ProviderInstanceId.make("acpRegistry"),
              config: undefined,
              environment: { KILO_DATA_DIR: root },
              configured: false,
            },
          ],
          settings: DEFAULT_SERVER_SETTINGS,
          windowStartMs: 0,
          retentionCutoffMs: 0,
          awaitRefresh: true,
        })
        .pipe(
          Effect.provideService(HostProcess.Environment, {}),
          Effect.provideService(HostProcess.HomeDirectory, temp),
        );

      expect(sources).toHaveLength(1);
      expect(sources[0]?.dir).toBe(root);
      expect(sources[0]?.files).toHaveLength(1);
      const records = sources[0]?.files?.[0]?.records ?? [];
      expect(records.map((record) => record.dedupeKey)).toEqual([
        "kilo:message-1",
        "kilo:message-2",
      ]);
      expect(records[1]).toMatchObject({ model: "claude-opus-5.5", reportedCostUsd: null });
    }).pipe(Effect.provide(NodeServices.layer)),
  );
});
