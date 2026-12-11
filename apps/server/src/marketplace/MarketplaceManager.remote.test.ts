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
      homeDirectory: baseDir,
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

  it.effect("tests an HTTP MCP item, seeds its catalog tools, and lets them be turned off", () =>
    withMarketplace(() =>
      Effect.gen(function* () {
        const marketplace = yield* MarketplaceManager.MarketplaceManager;
        yield* marketplace.install({
          ...installInput,
          itemId: "mcp:github",
          credentials: [{ key: "GITHUB_PERSONAL_ACCESS_TOKEN", value: "ghp_test" }],
        });

        const calls: Array<{ url: string; method: string; authorization: string | null }> = [];
        const originalFetch = globalThis.fetch;
        globalThis.fetch = (async (input, init) => {
          const headers = new Headers(init?.headers);
          const method = (JSON.parse(String(init?.body)) as { method: string }).method;
          calls.push({
            url: String(input),
            method,
            authorization: headers.get("authorization"),
          });
          const message = JSON.stringify({
            jsonrpc: "2.0",
            id: 1,
            result: {
              protocolVersion: "2024-11-05",
              capabilities: {},
              serverInfo: { name: "github", version: "1.0.0" },
            },
          });
          // GitHub's Streamable HTTP endpoint replies with SSE frames.
          return new Response(`event: message\ndata: ${message}\n\n`, {
            status: 200,
            headers: { "content-type": "text/event-stream" },
          });
        }) as typeof fetch;

        try {
          const result = yield* marketplace.test("mcp:github");
          assert.equal(result.health, "connected");
          assert.match(result.message ?? "", /catalog/);

          const catalogTools =
            MARKETPLACE_CATALOG.find((item) => item.id === "mcp:github")?.mcp?.tools ?? [];
          assert.isAbove(catalogTools.length, 0);
          assert.deepEqual(
            result.tools.map((tool) => tool.name),
            catalogTools.map((tool) => tool.name),
          );
          assert.isTrue(result.tools.every((tool) => tool.enabled));
          assert.equal(calls.length, 1);
          assert.equal(calls[0]?.url, "https://api.githubcopilot.com/mcp/");
          assert.equal(calls[0]?.method, "initialize");
          assert.equal(calls[0]?.authorization, "Bearer ghp_test");

          yield* marketplace.setTool({
            itemId: "mcp:github",
            toolName: "create_issue",
            enabled: false,
          });
          const listed = yield* marketplace.list();
          const tools =
            listed.items.find((item) => item.id === "mcp:github")?.installation?.tools ?? [];
          assert.isFalse(tools.find((tool) => tool.name === "create_issue")?.enabled);
        } finally {
          globalThis.fetch = originalFetch;
        }
      }),
    ),
  );
});
