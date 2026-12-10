// @effect-diagnostics nodeBuiltinImport:off -- Writes a temporary app library to read back.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { afterEach, assert, describe, it } from "@effect/vitest";

import { readLibraryMcpSelection } from "./libraryAssets.ts";

const roots: string[] = [];

async function libraryWith(contents: unknown, marketplace?: unknown): Promise<string> {
  const baseDir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "t3-library-assets-"));
  roots.push(baseDir);
  const library = NodePath.join(baseDir, "library");
  await NodeFSP.mkdir(library, { recursive: true });
  await NodeFSP.writeFile(NodePath.join(library, "mcp.json"), JSON.stringify(contents), "utf8");
  if (marketplace !== undefined) {
    await NodeFSP.writeFile(
      NodePath.join(library, "marketplace-state.json"),
      JSON.stringify(marketplace),
      "utf8",
    );
  }
  return baseDir;
}

afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => NodeFSP.rm(root, { recursive: true, force: true })),
  );
});

describe("readLibraryMcpSelection", () => {
  it("reads stdio and remote servers from every group", async () => {
    const baseDir = await libraryWith({
      mcpServers: {
        memory: { command: "npx", args: ["-y", "memory"], env: { TOKEN: "x" } },
        search: { type: "sse", url: "https://search.example/mcp", headers: { X: "y" } },
      },
      mcp: { disabled: { command: "node", disabled: true } },
    });

    const selection = await readLibraryMcpSelection(baseDir);

    assert.deepEqual(selection, {
      servers: [
        {
          name: "memory",
          transport: "stdio",
          command: "npx",
          args: ["-y", "memory"],
          env: { TOKEN: "x" },
        },
        {
          name: "search",
          transport: "sse",
          args: [],
          url: "https://search.example/mcp",
          headers: { X: "y" },
        },
      ],
      disabledTools: {},
    });
  });

  it("returns nothing for a missing or malformed library", async () => {
    assert.deepEqual(await readLibraryMcpSelection(NodePath.join(NodeOS.tmpdir(), "no-such-t3")), {
      servers: [],
      disabledTools: {},
    });
    const baseDir = await libraryWith([]);
    assert.deepEqual(await readLibraryMcpSelection(baseDir), { servers: [], disabledTools: {} });
  });

  it("keeps only the servers whose Marketplace scope matches the session", async () => {
    const baseDir = await libraryWith(
      {
        mcpServers: {
          memory: { command: "npx", args: ["-y", "memory"] },
          search: { command: "npx", args: ["-y", "search"] },
        },
      },
      {
        installations: {
          "mcp:memory": {
            itemId: "mcp:memory",
            enabled: true,
            scope: "project",
            projectIds: ["project-a"],
          },
          "mcp:search": {
            itemId: "mcp:search",
            enabled: true,
            scope: "project",
            projectIds: ["project-b"],
          },
        },
      },
    );

    const selection = await readLibraryMcpSelection(baseDir, { projectId: "project-a" });

    assert.deepEqual(
      selection.servers.map((server) => server.name),
      ["memory"],
    );
    assert.deepEqual(selection.disabledTools, {});
  });

  it("reports the tools Marketplace turned off for the server", async () => {
    const baseDir = await libraryWith(
      { mcpServers: { memory: { command: "npx", args: ["-y", "memory"] } } },
      {
        installations: {
          "mcp:memory": {
            itemId: "mcp:memory",
            enabled: true,
            scope: "global",
            tools: [
              { name: "create_entities", enabled: false },
              { name: "read_graph", enabled: true },
            ],
          },
        },
      },
    );

    const selection = await readLibraryMcpSelection(baseDir);

    assert.deepEqual(
      selection.servers.map((server) => server.name),
      ["memory"],
    );
    assert.deepEqual(selection.disabledTools, { memory: ["create_entities"] });
  });
});
