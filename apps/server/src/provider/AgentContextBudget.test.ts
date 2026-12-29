import { expect, it } from "@effect/vitest";
import { ProviderInstanceId } from "@ortres/contracts";
import {
  LEAN_MCP_TOOL_NAMES,
  mcpToolListJsonBytes,
} from "@ortres/provider-core/server/mcpToolProfile";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { McpServer } from "effect/ai";

import * as McpHttpServer from "../mcp/McpHttpServer.ts";
import { layerToolHandlerServices } from "../mcp/McpHttpServer.testkit.ts";
import {
  CLAUDE_PROVIDER,
  makeClaudeQueryOptions,
} from "../orchestration-v2/Adapters/ClaudeAdapterV2.ts";
import { buildCodexAdditionalContext } from "./CodexDeveloperInstructions.ts";
import budget from "./agentContextBudget.json" with { type: "json" };

const utf8Bytes = (text: string) => Buffer.byteLength(text, "utf8");

const claudeSystemAppend = () => {
  const { systemPrompt } = makeClaudeQueryOptions({
    modelSelection: {
      instanceId: ProviderInstanceId.make(CLAUDE_PROVIDER),
      model: "claude-opus-5-5",
    },
    nativeThreadId: "context-budget",
    resume: false,
    cwd: null,
    mcpServers: { "t3-code": { type: "http", url: "http://127.0.0.1/mcp" } },
  });
  return typeof systemPrompt === "object" && "append" in systemPrompt ? systemPrompt.append : "";
};

const codexAdditionalContext = () =>
  Object.values(
    buildCodexAdditionalContext(
      { model: "gpt-6.1-sol", modelName: "GPT-6.1 Sol", reasoningEffort: "high" },
      { browser: true, device: true },
    ),
  )
    .map((entry) => entry.value)
    .join("");

const layerAdvertisedTools = McpHttpServer.layerTools.pipe(
  Layer.provideMerge(McpHttpServer.layerInProcessMcpServer),
  Layer.provide(layerToolHandlerServices),
);

// Claude Code loads these tools up front instead of behind ToolSearch, outside this budget.
it.effect("only request_secret and send_to_user ask Claude Code to load them up front", () =>
  Effect.gen(function* () {
    const mcp = yield* McpServer.McpServer;
    const alwaysLoad = mcp.tools
      .filter(({ tool }) => tool._meta?.["anthropic/alwaysLoad"] !== undefined)
      .map(({ tool }) => [tool.name, tool._meta]);
    expect(alwaysLoad).toEqual([
      ["request_secret", { "anthropic/alwaysLoad": true }],
      ["send_to_user", { "anthropic/alwaysLoad": true }],
    ]);
  }).pipe(Effect.provide(layerAdvertisedTools)),
);

// CI rejects a PR that raises any value above main's agentContextBudget.json, so growth
// needs the agent-context-increase label. Lower the values when the text shrinks.
it.effect("agent context matches the committed budget", () =>
  Effect.gen(function* () {
    const mcp = yield* McpServer.McpServer;
    const measured = {
      claudeSystemAppendBytes: utf8Bytes(claudeSystemAppend()),
      codexAdditionalContextBytes: utf8Bytes(codexAdditionalContext()),
      // The model sees name, description and inputSchema; the rest is protocol metadata.
      mcpToolListJsonBytes: mcpToolListJsonBytes(
        mcp.tools.map(({ tool }) => tool),
        "full",
      ),
      // What a Pi session with the lean tool profile advertises.
      mcpLeanToolListJsonBytes: mcpToolListJsonBytes(
        mcp.tools.map(({ tool }) => tool),
        "lean",
      ),
    };

    expect(
      measured,
      "Set agentContextBudget.json to the measured values. Before you cut text to fit, run the evals that cover it (evals/README.md).",
    ).toEqual(budget);
  }).pipe(Effect.provide(layerAdvertisedTools)),
);

it.effect("every lean profile tool is one T3 advertises", () =>
  Effect.gen(function* () {
    const mcp = yield* McpServer.McpServer;
    const advertised = new Set(mcp.tools.map(({ tool }) => tool.name));
    expect(LEAN_MCP_TOOL_NAMES.filter((name) => !advertised.has(name))).toEqual([]);
  }).pipe(Effect.provide(layerAdvertisedTools)),
);
