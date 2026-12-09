import type { MarketplaceItem } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  capabilityEntries,
  mcpToolKey,
  mcpToolKeysOf,
  parseMcpToolKey,
} from "./capabilitySelection";

function mcpItem(id: string, tools: ReadonlyArray<{ name: string; enabled: boolean }>) {
  return {
    id,
    installation: {
      tools: tools.map((tool) => ({ ...tool, description: null })),
    },
  } as unknown as MarketplaceItem;
}

describe("capabilityEntries", () => {
  it("marks an assigned id with no available option as unavailable and removable", () => {
    const entries = capabilityEntries(
      [
        { id: "kept", label: "Kept" },
        { id: "other", label: "Other" },
      ],
      ["kept", "gone"],
    );
    expect(entries).toEqual([
      { id: "kept", label: "Kept", checked: true, unavailable: false },
      { id: "other", label: "Other", checked: false, unavailable: false },
      { id: "gone", label: "gone", checked: true, unavailable: true },
    ]);
  });
});

describe("MCP tool keys", () => {
  it("round-trips the server id and tool name", () => {
    const key = mcpToolKey("mcp:github", "search");
    expect(key).toBe("mcp:github/search");
    expect(parseMcpToolKey(key)).toEqual({ serverId: "mcp:github", toolName: "search" });
  });

  it("keeps the same tool name on two servers independent", () => {
    const first = mcpItem("a", [{ name: "search", enabled: true }]);
    const second = mcpItem("b", [{ name: "search", enabled: true }]);
    expect([...mcpToolKeysOf(first), ...mcpToolKeysOf(second)]).toEqual(["a/search", "b/search"]);
  });

  it("ignores disabled tools and malformed keys", () => {
    expect(
      mcpToolKeysOf(
        mcpItem("a", [
          { name: "on", enabled: true },
          { name: "off", enabled: false },
        ]),
      ),
    ).toEqual(["a/on"]);
    expect(parseMcpToolKey("bare-name")).toBeNull();
    expect(parseMcpToolKey("/leading")).toBeNull();
    expect(parseMcpToolKey("trailing/")).toBeNull();
  });
});
