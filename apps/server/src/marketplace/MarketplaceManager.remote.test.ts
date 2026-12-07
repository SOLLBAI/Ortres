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
import { MARKETPLACE_CATALOG } from "./catalog.ts";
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

describe("MarketplaceManager MCP catalog", () => {
  it("pins every npx server to the catalog version", () => {
    const npx = MARKETPLACE_CATALOG.flatMap((item) =>
      item.mcp?.command === "npx" ? [{ version: item.version, args: item.mcp.args }] : [],
    );
    assert.isAbove(npx.length, 0);
    for (const entry of npx) {
      assert.isNotNull(entry.version);
      assert.isTrue(entry.args.at(-1)?.endsWith(`@${entry.version}`), entry.args.join(" "));
    }
  });

  it("fills header credentials and drops a header that lacks one", () => {
    const headers = { Authorization: "Bearer ${TOKEN}", "X-Static": "on" };
    assert.deepEqual(MarketplaceManager.mcpRequestHeaders(headers, { TOKEN: "abc" }), {
      Authorization: "Bearer abc",
      "X-Static": "on",
    });
    assert.deepEqual(MarketplaceManager.mcpRequestHeaders(headers, {}), { "X-Static": "on" });
  });

  it.effect("connects GitHub MCP to GitHub's hosted server with the token as a header", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "ghp_test" }],
        });

        const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
        const config = JSON.parse(raw) as { mcpServers: Record<string, unknown> };
        assert.deepEqual(config.mcpServers.github, {
          type: "http",
          url: "https://api.githubcopilot.com/mcp/",
          headers: { Authorization: "Bearer ghp_test" },
          disabled: false,
        });
      }),
    ),
  );

  it.effect("shows an update for an install made before the catalog pinned versions", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        yield* marketplace.install(installInput);

        const statePath = path.join(libraryPath, "marketplace-state.json");
        const state = JSON.parse(yield* fs.readFileString(statePath)) as {
          installations: Record<string, { version: string | null }>;
        };
        const installed = state.installations["mcp:memory"];
        assert.isDefined(installed);
        state.installations["mcp:memory"] = { ...installed, version: null };
        yield* fs.writeFileString(statePath, JSON.stringify(state));

        const before = yield* marketplace.list();
        assert.isTrue(
          before.items.find((item) => item.id === "mcp:memory")?.installation?.updateAvailable,
        );

        const after = yield* marketplace.update("mcp:memory");
        const updated = after.items.find((item) => item.id === "mcp:memory");
        assert.isFalse(updated?.installation?.updateAvailable);
        assert.equal(updated?.installation?.version, "2.2.3");
      }),
    ),
  );
});
