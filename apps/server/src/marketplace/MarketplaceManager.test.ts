import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import type { MarketplaceSnapshot } from "@t3tools/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";

import * as AgentProfiles from "../agentProfiles/AgentProfileService.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerConfig from "../config.ts";
import * as MarketplaceManager from "./MarketplaceManager.ts";

const withMarketplace = <A, E>(
  body: (
    libraryPath: string,
  ) => Effect.Effect<
    A,
    E,
    MarketplaceManager.MarketplaceManager | FileSystem.FileSystem | Path.Path
  >,
) =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const baseDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-marketplace-" });
    const config = ServerConfig.layerTest(process.cwd(), baseDir);
    const marketplaceLayer = MarketplaceManager.layerWithOptions({
      dataDirectory: baseDir,
    }).pipe(
      Layer.provide(ServerSecretStore.layer),
      Layer.provide(AgentProfiles.layer),
      Layer.provide(config),
    );
    return yield* body(path.join(baseDir, "library")).pipe(Effect.provide(marketplaceLayer));
  }).pipe(Effect.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)));

const installInput = {
  itemId: "mcp:memory",
  scope: "global",
  projectIds: [],
  agentIds: [],
  configuration: [],
  credentials: [],
} as const;

describe("MarketplaceManager MCP config", () => {
  it.effect("installs the first MCP server into an empty library", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install(installInput);

        const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
        const config = JSON.parse(raw) as {
          mcpServers: Record<string, { disabled?: boolean }>;
        };
        assert.deepEqual(Object.keys(config.mcpServers), ["memory"]);
        assert.equal(config.mcpServers.memory?.disabled, false);
      }),
    ),
  );

  it.effect("uninstalls an MCP server when no mcp.json exists", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.uninstall("mcp:memory");
      }),
    ),
  );
});

describe("MarketplaceManager changes", () => {
  it.effect("pushes a snapshot when the state file changes on disk", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const subscribed = yield* Deferred.make<void>();
        const installed = yield* Deferred.make<MarketplaceSnapshot>();

        const fiber = yield* marketplace.streamChanges.pipe(
          Stream.tap((snapshot) =>
            Effect.gen(function* () {
              yield* Deferred.succeed(subscribed, undefined).pipe(Effect.ignore);
              if (
                snapshot.items.some(
                  (item) => item.id === "mcp:memory" && item.installation !== null,
                )
              ) {
                yield* Deferred.succeed(installed, snapshot).pipe(Effect.ignore);
              }
            }),
          ),
          Stream.runDrain,
          Effect.fork,
        );

        yield* Deferred.await(subscribed);
        const now = "2026-01-01T00:00:00.000Z";
        yield* fs.writeFileString(
          path.join(libraryPath, "marketplace-state.json"),
          JSON.stringify({
            version: 1,
            installations: {
              "mcp:memory": {
                itemId: "mcp:memory",
                version: null,
                installedAt: now,
                updatedAt: now,
                enabled: true,
                scope: "global",
                projectIds: [],
                agentIds: [],
                health: "ready",
                healthMessage: null,
                accountLabel: null,
                configuredCredentialKeys: [],
                tools: [],
                lastCheckedAt: null,
              },
            },
          }),
        );

        const snapshot = yield* Deferred.await(installed).pipe(Effect.timeout("5 seconds"));
        const memory = snapshot.items.find((item) => item.id === "mcp:memory");
        assert.isNotNull(memory?.installation);
        yield* Fiber.interrupt(fiber);
      }),
    ),
  );
});

describe("MarketplaceManager ownership", () => {
  it.effect("refuses to replace a skill the user added under the same name", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const skillFile = path.join(libraryPath, "skills", "code-review", "SKILL.md");
        yield* fs.makeDirectory(path.dirname(skillFile), { recursive: true });
        yield* fs.writeFileString(skillFile, "my own review steps");

        const error = yield* Effect.flip(
          marketplace.install({ ...installInput, itemId: "skill:code-review" }),
        );
        assert.match(error.detail, /did not install/);
        assert.equal(yield* fs.readFileString(skillFile), "my own review steps");

        yield* marketplace.uninstall("skill:code-review");
        assert.equal(yield* fs.readFileString(skillFile), "my own review steps");
      }),
    ),
  );

  it.effect("refuses to replace an MCP server the user added under the same name", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const configPath = path.join(libraryPath, "mcp.json");
        const userConfig = `${JSON.stringify({ mcpServers: { memory: { command: "my-memory" } } })}
`;
        yield* fs.makeDirectory(libraryPath, { recursive: true });
        yield* fs.writeFileString(configPath, userConfig);

        const error = yield* Effect.flip(marketplace.install(installInput));
        assert.match(error.detail, /did not install/);
        yield* marketplace.uninstall("mcp:memory");
        assert.equal(yield* fs.readFileString(configPath), userConfig);
      }),
    ),
  );

  it.effect("reinstalls and uninstalls what it installed itself", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const skillDirectory = path.join(libraryPath, "skills", "code-review");

        yield* marketplace.install({ ...installInput, itemId: "skill:code-review" });
        yield* marketplace.install({ ...installInput, itemId: "skill:code-review" });
        assert.isTrue(yield* fs.exists(path.join(skillDirectory, "SKILL.md")));

        yield* marketplace.uninstall("skill:code-review");
        assert.isFalse(yield* fs.exists(skillDirectory));
      }),
    ),
  );
});
