// @effect-diagnostics nodeBuiltinImport:off -- Tests the scanner's read-only disk walk.
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { scanAgentAssets } from "./AgentAssetsScanner.ts";

const createdRoots: string[] = [];

async function makeRoot(): Promise<string> {
  const root = await NodeFSP.mkdtemp(NodePath.join(NodeOS.tmpdir(), "t3-agent-assets-"));
  createdRoots.push(root);
  return root;
}

async function writeSkill(
  library: string,
  folder: string,
  name: string,
  description?: string,
): Promise<void> {
  const skillDirectory = NodePath.join(library, "skills", folder);
  await NodeFSP.mkdir(skillDirectory, { recursive: true });
  await NodeFSP.writeFile(
    NodePath.join(skillDirectory, "SKILL.md"),
    `---\nname: ${name}${description === undefined ? "" : `\ndescription: ${description}`}\n---\n`,
    "utf8",
  );
}

async function writeFile(path: string, contents: string): Promise<void> {
  await NodeFSP.mkdir(NodePath.dirname(path), { recursive: true });
  await NodeFSP.writeFile(path, contents, "utf8");
}

afterEach(async () => {
  await Promise.all(
    createdRoots.splice(0).map((root) => NodeFSP.rm(root, { recursive: true, force: true })),
  );
});

describe("scanAgentAssets", () => {
  it("lists only the app library's skills", async () => {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");
    const library = NodePath.join(dataDirectory, "library");
    await writeSkill(library, "alpha", "Alpha", "First skill");
    await writeSkill(library, "beta", "Beta");
    // Skills installed in another harness must not leak into the app list.
    await writeSkill(NodePath.join(home, ".claude"), "other", "Other");

    const result = await scanAgentAssets({
      homeDirectory: home,
      dataDirectory,
      now: "2026-01-01T00:00:00.000Z",
    });

    expect(result.skills.map((skill) => [skill.slug, skill.name])).toEqual([
      ["alpha", "Alpha"],
      ["beta", "Beta"],
    ]);
    expect(result.skills.every((skill) => skill.source === "M3 Code library")).toBe(true);
    expect(result.skills.find((skill) => skill.slug === "alpha")?.description).toBe("First skill");
    expect(result.skills.find((skill) => skill.slug === "beta")?.description).toBeNull();
    expect(result.scannedPaths).toEqual([NodePath.join(library, "skills")]);
    expect(result.scannedAt).toBe("2026-01-01T00:00:00.000Z");
  });

  it("reads MCP servers from the app library only", async () => {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");
    const mcpPath = NodePath.join(dataDirectory, "library", "mcp.json");
    await writeFile(
      mcpPath,
      JSON.stringify({
        mcpServers: {
          search: { url: "https://search.example/mcp" },
          offline: { command: "node", disabled: true },
        },
      }),
    );
    // MCP servers from a harness config must not appear.
    await writeFile(
      NodePath.join(home, ".claude.json"),
      JSON.stringify({ mcpServers: { outside: { command: "npx outside" } } }),
    );

    const result = await scanAgentAssets({
      homeDirectory: home,
      dataDirectory,
      now: "2026-01-01T00:00:00.000Z",
    });

    expect(result.mcpServers.map((server) => server.name)).toEqual(["offline", "search"]);
    expect(result.mcpServers.every((server) => server.path === mcpPath)).toBe(true);
    expect(result.mcpServers.find((server) => server.name === "search")?.url).toBe(
      "https://search.example/mcp",
    );
    expect(result.mcpServers.find((server) => server.name === "offline")?.disabled).toBe(true);
  });

  it("returns empty lists when the library has nothing installed", async () => {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");

    const result = await scanAgentAssets({
      homeDirectory: home,
      dataDirectory,
      now: "2026-01-01T00:00:00.000Z",
    });

    expect(result.skills).toEqual([]);
    expect(result.mcpServers).toEqual([]);
    expect(result.scannedPaths).toEqual([]);
  });
});
