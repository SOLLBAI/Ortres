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

const STATE_FILE = "marketplace-state.json";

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

describe("MarketplaceManager library writes", () => {
  it.effect("keeps every server when MCP installs run at once", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* Effect.forEach(
          ["mcp:memory", "mcp:sequential-thinking", "mcp:everything"],
          (itemId) => marketplace.install({ ...installInput, itemId }),
          { concurrency: "unbounded" },
        );

        const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
        const config = JSON.parse(raw) as { mcpServers: Record<string, unknown> };
        assert.deepEqual(Object.keys(config.mcpServers).toSorted(), [
          "everything",
          "memory",
          "sequential-thinking",
        ]);
      }),
    ),
  );

  it.effect("refuses to save over a state file it can't read", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const statePath = path.join(libraryPath, STATE_FILE);
        yield* fs.makeDirectory(libraryPath, { recursive: true });
        yield* fs.writeFileString(statePath, "{ not json");

        const failure = yield* Effect.flip(
          marketplace.install({ ...installInput, itemId: "skill:code-review" }),
        );

        assert.include(failure.detail, "Fix or remove that file");
        assert.equal(yield* fs.readFileString(statePath), "{ not json");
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

describe("MarketplaceManager secrets and state", () => {
  const github = { ...installInput, itemId: "mcp:github" };
  const pat = [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "ghp_test" }];
  const readServers = (libraryPath: string) =>
    Effect.gen(function* () {
      const fs = yield* FileSystem.FileSystem;
      const path = yield* Path.Path;
      const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
      return (JSON.parse(raw) as { mcpServers: Record<string, { env?: Record<string, string> }> })
        .mcpServers;
    });
  const healthOf = (
    snapshot: { items: ReadonlyArray<{ id: string; installation: { health: string } | null }> },
    id: string,
  ) => snapshot.items.find((item) => item.id === id)?.installation?.health;

  it.effect("keeps the GitHub MCP token when the GitHub integration is uninstalled", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        yield* marketplace.install({ ...installInput, itemId: "integration:github" });
        yield* marketplace.install({ ...github, credentials: pat });

        yield* marketplace.uninstall("integration:github");
        yield* marketplace.setEnabled({ itemId: "mcp:github", enabled: false });
        yield* marketplace.setEnabled({ itemId: "mcp:github", enabled: true });

        const servers = yield* readServers(libraryPath);
        assert.deepEqual(servers.github?.env, { GITHUB_PERSONAL_ACCESS_TOKEN: "ghp_test" });
      }),
    ),
  );

  it.effect("forgets an MCP server's token when it is uninstalled", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        yield* marketplace.install({ ...github, credentials: pat });
        yield* marketplace.uninstall("mcp:github");
        yield* marketplace.install(github);

        const updated = yield* marketplace.update("mcp:github");

        assert.isUndefined((yield* readServers(libraryPath)).github?.env);
        assert.equal(healthOf(updated, "mcp:github"), "needs-setup");
      }),
    ),
  );

  it.effect("keeps a disabled skill disabled when it is updated or refreshed", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const skill = { ...installInput, itemId: "skill:code-review" };
        yield* marketplace.install(skill);
        yield* marketplace.setEnabled({ itemId: skill.itemId, enabled: false });

        yield* marketplace.update(skill.itemId);
        yield* marketplace.configure({ itemId: skill.itemId, configuration: [], credentials: [] });

        assert.isFalse(yield* fs.exists(path.join(libraryPath, "skills", "code-review")));
        assert.isTrue(
          yield* fs.exists(
            path.join(libraryPath, ".marketplace-disabled", "code-review", "SKILL.md"),
          ),
        );
      }),
    ),
  );
});
