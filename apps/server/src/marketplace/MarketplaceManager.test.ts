import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { afterEach, assert, beforeEach, describe, it } from "@effect/vitest";
import type { MarketplaceSnapshot } from "@ortres/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Stream from "effect/Stream";
import { vi } from "vite-plus/test";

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
    | MarketplaceManager.MarketplaceManager
    | ServerSecretStore.ServerSecretStore
    | FileSystem.FileSystem
    | Path.Path
  >,
) =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const baseDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3-marketplace-" });
    const config = ServerConfig.layerTest(process.cwd(), baseDir);
    const secretsLayer = ServerSecretStore.layer.pipe(Layer.provide(config));
    const marketplaceLayer = MarketplaceManager.layerWithOptions({
      dataDirectory: baseDir,
      homeDirectory: baseDir,
    }).pipe(Layer.provide(secretsLayer), Layer.provide(AgentProfiles.layer), Layer.provide(config));
    return yield* body(path.join(baseDir, "library")).pipe(
      Effect.provide(Layer.merge(marketplaceLayer, secretsLayer)),
    );
  }).pipe(Effect.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)));

const installInput = {
  itemId: "mcp:memory",
  scope: "global",
  projectIds: [],
  agentIds: [],
  configuration: [],
  credentials: [],
} as const;

describe("MarketplaceManager catalog copy", () => {
  it("says plainly that an integration token is verified and stored, not used", () => {
    for (const item of MARKETPLACE_CATALOG.filter((entry) => entry.category === "integration")) {
      assert.match(item.description, /verif/i, item.id);
      assert.match(item.description, /store/i, item.id);
      assert.isFalse(/can use/i.test(item.description), item.id);
      assert.isFalse(/Nexus/i.test(item.description), item.id);
    }
  });
});

describe("MarketplaceManager MCP test", () => {
  it("runs npx through cmd.exe on Windows and directly elsewhere", () => {
    const windows = MarketplaceManager.stdioSpawnCommand("win32", "npx", [
      "-y",
      "@modelcontextprotocol/server-memory",
      "a b",
    ]);
    assert.isTrue(windows.file.endsWith("cmd.exe"));
    assert.deepEqual(windows.args, [
      "/d",
      "/s",
      "/c",
      '"npx.cmd -y @modelcontextprotocol/server-memory "a b""',
    ]);
    assert.isTrue(windows.verbatim);
    assert.throws(() => MarketplaceManager.stdioSpawnCommand("win32", "npx", ["x&calc"]));
    assert.deepEqual(MarketplaceManager.stdioSpawnCommand("linux", "npx", ["-y", "pkg"]), {
      file: "npx",
      args: ["-y", "pkg"],
      verbatim: false,
    });
  });

  describe("with no PATH", () => {
    // Emptied outside Effect code, so neither npx nor npx.cmd can be found.
    let path: string | undefined;
    beforeEach(() => {
      path = process.env.PATH;
      process.env.PATH = "";
    });
    afterEach(() => {
      process.env.PATH = path;
    });

    it.effect("marks the server as failing when its test can't start it", () =>
      withMarketplace(() =>
        Effect.gen(function* () {
          const marketplace = yield* MarketplaceManager.MarketplaceManager;
          yield* marketplace.install(installInput);

          const result = yield* marketplace.test("mcp:memory");

          assert.equal(result.health, "error");
          const listed = yield* marketplace.list();
          const memory = listed.items.find((item) => item.id === "mcp:memory");
          assert.equal(memory?.installation?.health, "error");
        }),
      ),
    );
  });
});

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

  it.effect("keeps every server when MCP installs run concurrently", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const itemIds = ["mcp:memory", "mcp:sequential-thinking", "mcp:everything"];

        yield* Effect.forEach(
          itemIds,
          (itemId) => marketplace.install({ ...installInput, itemId }),
          { concurrency: "unbounded" },
        );

        const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
        const config = JSON.parse(raw) as { mcpServers: Record<string, unknown> };
        assert.deepEqual(Object.keys(config.mcpServers).sort(), [
          "everything",
          "memory",
          "sequential-thinking",
        ]);

        const snapshot = yield* marketplace.list();
        for (const itemId of itemIds) {
          assert.isDefined(snapshot.items.find((item) => item.id === itemId)?.installation);
        }
      }),
    ),
  );

  it.effect("refuses to overwrite a state file it cannot parse", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const statePath = path.join(libraryPath, "marketplace-state.json");
        const corrupt = "{ not valid json";
        yield* fs.makeDirectory(libraryPath, { recursive: true });
        yield* fs.writeFileString(statePath, corrupt);

        const error = yield* Effect.flip(marketplace.install(installInput));

        assert.match(error.detail, /unreadable|malformed/);
        assert.equal(yield* fs.readFileString(statePath), corrupt);
      }),
    ),
  );

  it.effect("refuses to overwrite an mcp.json it cannot parse", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const configPath = path.join(libraryPath, "mcp.json");
        const corrupt = `{"mcpServers": {"mine": {"command": "my-server"}},}`;
        yield* fs.makeDirectory(libraryPath, { recursive: true });
        yield* fs.writeFileString(configPath, corrupt);

        const error = yield* Effect.flip(marketplace.install(installInput));

        assert.match(error.detail, /mcp\.json is unreadable/);
        assert.equal(yield* fs.readFileString(configPath), corrupt);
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
  it.live("pushes a snapshot when the state file changes on disk", () =>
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
          Effect.forkChild({ startImmediately: true }),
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

  it.effect(
    "uninstall does not delete a same-named skill the user wrote after the install was removed",
    () =>
      withMarketplace((libraryPath) =>
        Effect.gen(function* () {
          const fs = yield* FileSystem.FileSystem;
          const path = yield* Path.Path;
          const marketplace = yield* MarketplaceManager.MarketplaceManager;
          const skillDirectory = path.join(libraryPath, "skills", "code-review");
          const skillFile = path.join(skillDirectory, "SKILL.md");

          yield* marketplace.install({ ...installInput, itemId: "skill:code-review" });
          assert.isTrue(yield* fs.exists(skillFile));

          // The installed folder goes away outside Marketplace (Settings Remove), and the
          // user adds their own skill under the same name. The record is stale now.
          yield* fs.remove(skillDirectory, { recursive: true });
          yield* fs.makeDirectory(skillDirectory, { recursive: true });
          yield* fs.writeFileString(skillFile, "my own review steps");

          const snapshot = yield* marketplace.uninstall("skill:code-review");
          assert.equal(yield* fs.readFileString(skillFile), "my own review steps");
          assert.isNull(
            snapshot.items.find((item) => item.id === "skill:code-review")?.installation ?? null,
          );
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
        const linkedSkill = path.join(
          path.dirname(libraryPath),
          ".agents",
          "skills",
          "code-review",
        );
        assert.isTrue(yield* fs.exists(linkedSkill));

        yield* marketplace.uninstall("skill:code-review");
        assert.isFalse(yield* fs.exists(skillDirectory));
        assert.isFalse(yield* fs.exists(linkedSkill));
      }),
    ),
  );
});

/** An integration checks its token with the provider: GitHub knows every one here. */
const withGitHub = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.acquireUseRelease(
    Effect.sync(() => vi.stubGlobal("fetch", async () => Response.json({ login: "octo" }))),
    () => effect,
    () => Effect.sync(() => vi.unstubAllGlobals()),
  );

const encodeSecret = (value: unknown): Uint8Array =>
  new TextEncoder().encode(JSON.stringify(value));

const decodeSecret = (bytes: Uint8Array): Record<string, string> =>
  JSON.parse(new TextDecoder().decode(bytes)) as Record<string, string>;

const installationOf = (
  snapshot: { items: ReadonlyArray<{ id: string; installation: unknown }> },
  itemId: string,
) =>
  snapshot.items.find((item) => item.id === itemId)?.installation as
    | {
        enabled: boolean;
        health: string;
        updateAvailable: boolean;
        scope: string;
        projectIds: ReadonlyArray<string>;
        agentIds: ReadonlyArray<string>;
      }
    | null
    | undefined;

describe("MarketplaceManager credentials", () => {
  it.effect("keeps the integration and MCP tokens in separate secret keys", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const secrets = yield* ServerSecretStore.ServerSecretStore;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "mcp-token" }],
        });
        yield* secrets.set(
          "marketplace-integration-github",
          encodeSecret({ token: "integration-token" }),
        );
        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "mcp-token-2" }],
        });

        const mcp = yield* secrets.get("marketplace-mcp-github");
        const integration = yield* secrets.get("marketplace-integration-github");
        assert.isTrue(Option.isSome(mcp));
        assert.isTrue(Option.isSome(integration));
        assert.deepEqual(decodeSecret(Option.getOrThrow(mcp)), {
          GITHUB_PERSONAL_ACCESS_TOKEN: "mcp-token-2",
        });
        assert.deepEqual(decodeSecret(Option.getOrThrow(integration)), {
          token: "integration-token",
        });
        assert.isTrue(Option.isNone(yield* secrets.get("marketplace-github")));
      }),
    ),
  );

  it.effect("keeps the credential stored under the legacy slug-only key readable", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const secrets = yield* ServerSecretStore.ServerSecretStore;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "mcp-token" }],
        });
        yield* secrets.remove("marketplace-mcp-github");
        yield* secrets.set(
          "marketplace-github",
          encodeSecret({ GITHUB_PERSONAL_ACCESS_TOKEN: "legacy-token" }),
        );

        yield* marketplace.configure({
          itemId: "mcp:github",
          configuration: [],
          credentials: [],
        });

        const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
        const config = JSON.parse(raw) as {
          mcpServers: Record<string, { headers?: Record<string, string> }>;
        };
        assert.equal(config.mcpServers.github?.headers?.Authorization, "Bearer legacy-token");
        assert.equal(installationOf(yield* marketplace.list(), "mcp:github")?.health, "ready");
      }),
    ),
  );

  it.effect("uninstall removes the credential for every category", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const secrets = yield* ServerSecretStore.ServerSecretStore;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "mcp-token" }],
        });
        yield* withGitHub(
          marketplace.install({
            ...installInput,
            itemId: "integration:github",
            credentials: [{ key: "token", value: "integration-token" }],
          }),
        );

        yield* marketplace.uninstall("mcp:github");
        assert.isTrue(Option.isNone(yield* secrets.get("marketplace-mcp-github")));
        assert.isTrue(Option.isNone(yield* secrets.get("marketplace-github")));
        assert.isTrue(Option.isSome(yield* secrets.get("marketplace-integration-github")));

        yield* secrets.set("marketplace-github", encodeSecret({ token: "legacy-token" }));
        yield* marketplace.uninstall("integration:github");
        assert.isTrue(Option.isNone(yield* secrets.get("marketplace-integration-github")));
        assert.isTrue(Option.isNone(yield* secrets.get("marketplace-github")));
      }),
    ),
  );

  it.effect("reinstalling without a token is refused and writes no server", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "mcp-token" }],
        });
        yield* marketplace.uninstall("mcp:github");
        const error = yield* Effect.flip(
          marketplace.install({ ...installInput, itemId: "mcp:github", credentials: [] }),
        );
        assert.match(error.detail, /Missing required credential/);

        const raw = yield* fs.readFileString(path.join(libraryPath, "mcp.json"));
        const config = JSON.parse(raw) as { mcpServers: Record<string, unknown> };
        assert.isUndefined(config.mcpServers.github);
        assert.isNull(installationOf(yield* marketplace.list(), "mcp:github"));
      }),
    ),
  );
});

describe("MarketplaceManager enabled state", () => {
  it.effect("update and configure keep a disabled skill disabled", () =>
    withMarketplace((libraryPath) =>
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const active = path.join(libraryPath, "skills", "code-review");
        const disabled = path.join(libraryPath, ".marketplace-disabled", "code-review");

        yield* marketplace.install({ ...installInput, itemId: "skill:code-review" });
        yield* marketplace.setEnabled({ itemId: "skill:code-review", enabled: false });
        yield* marketplace.update("skill:code-review");
        assert.isFalse(yield* fs.exists(active));
        assert.isTrue(yield* fs.exists(path.join(disabled, "SKILL.md")));

        yield* marketplace.configure({
          itemId: "skill:code-review",
          configuration: [],
          credentials: [],
        });
        assert.isFalse(yield* fs.exists(active));
        assert.isTrue(yield* fs.exists(path.join(disabled, "SKILL.md")));
        const installation = installationOf(yield* marketplace.list(), "skill:code-review");
        assert.equal(installation?.enabled, false);
        assert.equal(installation?.health, "disabled");
      }),
    ),
  );
});

describe("MarketplaceManager health", () => {
  it.effect("update does not report ready without the required credential", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "mcp-token" }],
        });
        yield* marketplace.configure({
          itemId: "mcp:github",
          configuration: [],
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "" }],
        });
        assert.equal(
          installationOf(yield* marketplace.list(), "mcp:github")?.health,
          "needs-setup",
        );

        yield* marketplace.update("mcp:github");
        assert.equal(
          installationOf(yield* marketplace.list(), "mcp:github")?.health,
          "needs-setup",
        );
      }),
    ),
  );
});

describe("MarketplaceManager required credentials", () => {
  it.effect("refuses to install an integration without its required token", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        const error = yield* Effect.flip(
          marketplace.install({
            ...installInput,
            itemId: "integration:github",
            credentials: [],
          }),
        );
        assert.match(error.detail, /Missing required credential/);
        assert.isNull(installationOf(yield* marketplace.list(), "integration:github"));
      }),
    ),
  );

  it.effect("refuses to install an MCP server without its required env", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        const error = yield* Effect.flip(
          marketplace.install({ ...installInput, itemId: "mcp:github", credentials: [] }),
        );
        assert.match(error.detail, /Missing required credential/);
      }),
    ),
  );

  it.effect("allows installing an MCP server with no required env", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({ ...installInput, itemId: "mcp:memory" });
        assert.equal(installationOf(yield* marketplace.list(), "mcp:memory")?.health, "ready");
      }),
    ),
  );
});

describe("MarketplaceManager credential clearing", () => {
  it.effect("removes a credential when configure submits an empty value", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const secrets = yield* ServerSecretStore.ServerSecretStore;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "initial" }],
        });
        assert.isTrue(Option.isSome(yield* secrets.get("marketplace-mcp-github")));

        yield* marketplace.configure({
          itemId: "mcp:github",
          configuration: [],
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "" }],
        });

        const stored = yield* secrets.get("marketplace-mcp-github");
        assert.deepEqual(decodeSecret(Option.getOrThrow(stored)), {});
        assert.equal(
          installationOf(yield* marketplace.list(), "mcp:github")?.health,
          "needs-setup",
        );
      }),
    ),
  );

  it.effect("keeps a credential when configure submits no entry for it", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const secrets = yield* ServerSecretStore.ServerSecretStore;

        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "initial" }],
        });

        yield* marketplace.configure({
          itemId: "mcp:github",
          configuration: [],
          credentials: [],
        });

        const stored = yield* secrets.get("marketplace-mcp-github");
        assert.isTrue(Option.isSome(stored));
        assert.deepEqual(decodeSecret(Option.getOrThrow(stored)), {
          GITHUB_PERSONAL_ACCESS_TOKEN: "initial",
        });
      }),
    ),
  );

  it.effect("lets an integration drop its token and go back to needs-setup", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        const secrets = yield* ServerSecretStore.ServerSecretStore;

        yield* withGitHub(
          marketplace.install({
            ...installInput,
            itemId: "integration:github",
            credentials: [{ key: "token", value: "ghp_test" }],
          }),
        );
        assert.equal(
          installationOf(yield* marketplace.list(), "integration:github")?.health,
          "connected",
        );

        yield* marketplace.configure({
          itemId: "integration:github",
          configuration: [],
          credentials: [{ key: "token", value: "" }],
        });

        const stored = yield* secrets.get("marketplace-integration-github");
        assert.deepEqual(decodeSecret(Option.getOrThrow(stored)), {});
        assert.equal(
          installationOf(yield* marketplace.list(), "integration:github")?.health,
          "needs-setup",
        );
      }),
    ),
  );
});

describe("MarketplaceManager scope enforcement", () => {
  it.effect("refuses to assign a project scope with no projects selected", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({ ...installInput, itemId: "mcp:memory" });
        const error = yield* Effect.flip(
          marketplace.assign({
            itemId: "mcp:memory",
            scope: "project",
            projectIds: [],
            agentIds: [],
          }),
        );
        assert.match(error.detail, /Select at least one project/);
      }),
    ),
  );

  it.effect("refuses to assign an agent scope with no agents selected", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({ ...installInput, itemId: "mcp:memory" });
        const error = yield* Effect.flip(
          marketplace.assign({
            itemId: "mcp:memory",
            scope: "agent",
            projectIds: [],
            agentIds: [],
          }),
        );
        assert.match(error.detail, /Select at least one agent/);
      }),
    ),
  );

  it.effect("accepts a project scope with at least one project", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({ ...installInput, itemId: "mcp:memory" });
        yield* marketplace.assign({
          itemId: "mcp:memory",
          scope: "project",
          projectIds: ["proj-1"],
          agentIds: [],
        });
        const installation = installationOf(yield* marketplace.list(), "mcp:memory");
        assert.equal(installation?.enabled, true);
        assert.equal(installation?.scope, "project");
        assert.deepEqual(installation?.projectIds, ["proj-1"]);
      }),
    ),
  );

  it.effect("ignores a narrower scope for a category that cannot honour it", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;

        yield* marketplace.install({
          ...installInput,
          itemId: "skill:code-review",
          scope: "project",
          projectIds: ["proj-1"],
        });
        const installed = installationOf(yield* marketplace.list(), "skill:code-review");
        assert.equal(installed?.scope, "global");
        assert.deepEqual(installed?.projectIds, []);

        yield* marketplace.assign({
          itemId: "skill:code-review",
          scope: "agent",
          projectIds: [],
          agentIds: ["agent-1"],
        });
        const assigned = installationOf(yield* marketplace.list(), "skill:code-review");
        assert.equal(assigned?.scope, "global");
        assert.deepEqual(assigned?.agentIds, []);
      }),
    ),
  );
});
