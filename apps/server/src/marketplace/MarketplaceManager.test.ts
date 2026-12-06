import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";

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
