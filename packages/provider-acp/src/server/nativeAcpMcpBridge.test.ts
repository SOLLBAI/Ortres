import * as NodePath from "@effect/platform-node/NodePath";
import { describe, expect, it } from "@effect/vitest";
import { ThreadId } from "@t3tools/contracts";
import type { McpProviderSessionConfig } from "@t3tools/provider-core/server/mcpSession";
import * as Path from "effect/Path";
import * as Effect from "effect/Effect";

import { acpMcpContext } from "./adapter.ts";
import { acpMcpBridgeCandidates } from "./nativeAcpMcpBridge.ts";

const session = {
  threadId: ThreadId.make("thread-a"),
  endpoint: "http://127.0.0.1:1/mcp",
  authorizationHeader: "Bearer test",
} as McpProviderSessionConfig;

const self = { command: "/opt/m3/m3-code", entrypoint: "/opt/m3/bin.mjs" };

describe("native ACP MCP bridge", () => {
  it("spawns the native binary without the Node runtime when one is found", () => {
    const [server] = acpMcpContext(
      session,
      self,
      false,
      false,
      undefined,
      false,
      "/opt/m3/t3-acp-mcp-bridge",
    ).servers;
    expect(server).toEqual({
      name: "t3-code",
      command: "/opt/m3/t3-acp-mcp-bridge",
      args: [],
      env: [
        { name: "T3_ACP_MCP_ENDPOINT", value: "http://127.0.0.1:1/mcp" },
        { name: "T3_ACP_MCP_AUTHORIZATION", value: "Bearer test" },
      ],
    });
  });

  it("falls back to the Node acp-mcp-bridge subcommand", () => {
    const [server] = acpMcpContext(session, self, false, false, undefined).servers;
    expect(server).toMatchObject({
      command: "/opt/m3/m3-code",
      args: ["/opt/m3/bin.mjs", "acp-mcp-bridge"],
      env: [{ name: "ELECTRON_RUN_AS_NODE", value: "1" }, {}, {}],
    });
  });

  it.effect("looks in the packaged resources before the Cargo output", () =>
    Effect.gen(function* () {
      const path = yield* Path.Path;
      const candidates = acpMcpBridgeCandidates({
        path,
        platform: "linux",
        executablePath: "/opt/m3/m3-code",
        resourcesPath: "/opt/m3/resources",
        moduleDirectory: "/opt/m3/resources/server.asar/apps/server/dist",
      });
      expect(candidates[0]).toBe("/opt/m3/resources/acp-mcp-bridge/t3-acp-mcp-bridge");
      expect(new Set(candidates).size).toBe(candidates.length);
      expect(candidates.at(-1)).toMatch(
        /native\/acp-mcp-bridge\/target\/debug\/t3-acp-mcp-bridge$/,
      );
    }).pipe(Effect.provide(NodePath.layerPosix)),
  );
});
