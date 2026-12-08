// @effect-diagnostics nodeBuiltinImport:off -- Writes a temporary app library to read back.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { afterEach, assert, describe, it } from "@effect/vitest";

import { readLibraryMcpServers } from "./libraryAssets.ts";

const roots: string[] = [];

async function libraryWith(contents: unknown): Promise<string> {
  const baseDir = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "t3-library-assets-"));
  roots.push(baseDir);
  const library = NodePath.join(baseDir, "library");
  await NodeFSP.mkdir(library, { recursive: true });
  await NodeFSP.writeFile(NodePath.join(library, "mcp.json"), JSON.stringify(contents), "utf8");
  return baseDir;
}

afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => NodeFSP.rm(root, { recursive: true, force: true })),
  );
});

describe("readLibraryMcpServers", () => {
  it("reads stdio and remote servers from every group", async () => {
    const baseDir = await libraryWith({
      mcpServers: {
        memory: { command: "npx", args: ["-y", "memory"], env: { TOKEN: "x" } },
        search: { type: "sse", url: "https://search.example/mcp", headers: { X: "y" } },
      },
      mcp: { disabled: { command: "node", disabled: true } },
    });

    const servers = await readLibraryMcpServers(baseDir);

    assert.deepEqual(servers, [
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
    ]);
  });

  it("returns nothing for a missing or malformed library", async () => {
    assert.deepEqual(await readLibraryMcpServers(NodePath.join(NodeOS.tmpdir(), "no-such-t3")), []);
    const baseDir = await libraryWith([]);
    assert.deepEqual(await readLibraryMcpServers(baseDir), []);
  });
});
