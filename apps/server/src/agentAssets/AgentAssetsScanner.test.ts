// @effect-diagnostics nodeBuiltinImport:off -- Tests the scanner's read-only disk walk.
import { AgentAssetsError, ProjectId, type AgentAssetsProjectRoot } from "@ortres/contracts";
import { afterEach, describe, expect, it } from "@effect/vitest";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as AgentAssetsScanner from "./AgentAssetsScanner.ts";
import { listLibrarySkills } from "./SkillLibrary.ts";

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

// A local folder spelled as a network path, so the test never contacts a host.
const networkSpelling = (root: string) =>
  Effect.map(HostProcess.isWindows, (isWindows) => (isWindows ? `\\\\?\\${root}` : `//${root}`));

function withScanner<A, E>(
  homeDirectory: string,
  dataDirectory: string,
  knownWorkspaceRoots: ReadonlyArray<string>,
  use: (scanner: AgentAssetsScanner.AgentAssetsScanner["Service"]) => Effect.Effect<A, E>,
) {
  return Effect.flatMap(AgentAssetsScanner.AgentAssetsScanner, use).pipe(
    Effect.provide(
      AgentAssetsScanner.makeLayer({ homeDirectory, dataDirectory }).pipe(
        Layer.provide(
          Layer.mock(ProjectStore.ProjectStoreV2)({
            listShells: () =>
              Effect.succeed(
                knownWorkspaceRoots.map((workspaceRoot, index) => ({
                  id: ProjectId.make(`project-${index + 1}`),
                  title: `Project ${index + 1}`,
                  workspaceRoot,
                  defaultModelSelection: null,
                  scripts: [],
                  createdAt: "2026-01-01T00:00:00.000Z",
                  updatedAt: "2026-01-01T00:00:00.000Z",
                })),
              ),
          }),
        ),
      ),
    ),
  );
}

describe("scanAgentAssets", () => {
  it("lists the app library and skills configured in a harness", async () => {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");
    const library = NodePath.join(dataDirectory, "library");
    await writeSkill(library, "alpha", "Alpha", "First skill");
    await writeSkill(library, "beta", "Beta");
    // Skills installed in a harness are listed too, marked by that harness.
    await writeSkill(NodePath.join(home, ".claude"), "other", "Other");

    const result = await AgentAssetsScanner.scanAgentAssets({
      homeDirectory: home,
      dataDirectory,
      now: "2026-01-01T00:00:00.000Z",
    });

    expect(result.skills.map((skill) => [skill.slug, skill.name, skill.origin])).toEqual([
      ["alpha", "Alpha", "library"],
      ["beta", "Beta", "library"],
      ["other", "Other", "harness"],
    ]);
    expect(result.skills.find((skill) => skill.slug === "other")?.source).toBe("Claude Code");
    expect(result.skills.find((skill) => skill.slug === "alpha")?.description).toBe("First skill");
    expect(result.skills.find((skill) => skill.slug === "beta")?.description).toBeNull();
    expect(result.scannedPaths).toEqual([
      NodePath.join(library, "skills"),
      NodePath.join(home, ".claude", "skills"),
    ]);
    expect(result.scannedAt).toBe("2026-01-01T00:00:00.000Z");
  });

  it("offers the library as a Claude plugin that names its skills", async () => {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");
    const library = NodePath.join(dataDirectory, "library");
    expect(await AgentAssetsScanner.ensureLibraryClaudePlugin(library)).toBeNull();
    await writeSkill(library, "alpha", "Alpha", "First skill");

    const plugin = await AgentAssetsScanner.ensureLibraryClaudePlugin(library);

    expect(plugin?.directory).toBe(library);
    expect(plugin?.skills).toEqual([{ slug: "alpha", name: "Alpha", description: "First skill" }]);
  });

  it("reads MCP servers from the app library and harness configs", async () => {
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
    // MCP servers from a harness config are listed too, marked by that harness.
    await writeFile(
      NodePath.join(home, ".claude.json"),
      JSON.stringify({ mcpServers: { outside: { command: "npx outside" } } }),
    );

    const result = await AgentAssetsScanner.scanAgentAssets({
      homeDirectory: home,
      dataDirectory,
      now: "2026-01-01T00:00:00.000Z",
    });

    expect(result.mcpServers.map((server) => [server.name, server.origin])).toEqual([
      ["offline", "library"],
      ["search", "library"],
      ["outside", "harness"],
    ]);
    expect(result.mcpServers.find((server) => server.name === "outside")?.path).toBe(
      NodePath.join(home, ".claude.json"),
    );
    expect(result.mcpServers.find((server) => server.name === "search")?.url).toBe(
      "https://search.example/mcp",
    );
    expect(result.mcpServers.find((server) => server.name === "offline")?.disabled).toBe(true);
  });

  it("returns empty lists when the library has nothing installed", async () => {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");

    const result = await AgentAssetsScanner.scanAgentAssets({
      homeDirectory: home,
      dataDirectory,
      now: "2026-01-01T00:00:00.000Z",
    });

    expect(result.skills).toEqual([]);
    expect(result.mcpServers).toEqual([]);
    expect(result.scannedPaths).toEqual([]);
  });
});

describe("dataDirectoryOf", () => {
  it("treats an empty ORTRES_HOME as unset", () => {
    const home = NodePath.join(NodeOS.tmpdir(), "t3-home-for-data-dir");
    const original = process.env.ORTRES_HOME;
    process.env.ORTRES_HOME = "";
    try {
      expect(AgentAssetsScanner.dataDirectoryOf({ homeDirectory: home })).toBe(
        NodePath.join(home, ".ortres"),
      );
    } finally {
      if (original === undefined) delete process.env.ORTRES_HOME;
      else process.env.ORTRES_HOME = original;
    }
  });

  it("uses an injected data directory over the environment", () => {
    const original = process.env.ORTRES_HOME;
    process.env.ORTRES_HOME = NodePath.join(NodeOS.tmpdir(), "t3-env-home");
    try {
      expect(
        AgentAssetsScanner.dataDirectoryOf({
          homeDirectory: NodePath.join(NodeOS.tmpdir(), "home"),
          dataDirectory: NodePath.join(NodeOS.tmpdir(), "server-base"),
        }),
      ).toBe(NodePath.join(NodeOS.tmpdir(), "server-base"));
    } finally {
      if (original === undefined) delete process.env.ORTRES_HOME;
      else process.env.ORTRES_HOME = original;
    }
  });
});

describe("AgentAssetsScanner.scan", () => {
  async function makeProject(serverName: string): Promise<string> {
    const root = await makeRoot();
    await writeFile(
      NodePath.join(root, ".mcp.json"),
      JSON.stringify({ mcpServers: { [serverName]: { command: "node" } } }),
    );
    return root;
  }

  const scanProjects = (
    knownWorkspaceRoots: ReadonlyArray<string>,
    projectRoots: ReadonlyArray<AgentAssetsProjectRoot>,
  ) =>
    Effect.flatMap(AgentAssetsScanner.AgentAssetsScanner, (scanner) =>
      scanner.scan({ projectRoots }),
    ).pipe(
      Effect.map((result) =>
        result.mcpServers
          .filter((server) => server.origin === "project")
          .map((server) => server.name),
      ),
      Effect.provide(
        AgentAssetsScanner.layer.pipe(
          Layer.provide(
            Layer.mock(ProjectStore.ProjectStoreV2)({
              listShells: () =>
                Effect.succeed(
                  knownWorkspaceRoots.map((workspaceRoot, index) => ({
                    id: ProjectId.make(`project-${index + 1}`),
                    title: `Project ${index + 1}`,
                    workspaceRoot,
                    defaultModelSelection: null,
                    scripts: [],
                    createdAt: "2026-01-01T00:00:00.000Z",
                    updatedAt: "2026-01-01T00:00:00.000Z",
                  })),
                ),
            }),
          ),
        ),
      ),
    );

  it.effect("scans a known project root and drops a path the environment does not know", () =>
    Effect.gen(function* () {
      const known = yield* Effect.promise(() => makeProject("known"));
      const unknown = yield* Effect.promise(() => makeProject("unknown"));

      const names = yield* scanProjects(
        [known],
        [
          { path: `${known}${NodePath.sep}`, title: "Known" },
          { path: unknown, title: "Unknown" },
        ],
      );

      expect(names).toEqual(["known"]);
    }),
  );

  it.effect("lists a project's skills from .agents/skills and .claude/skills", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      yield* Effect.promise(() =>
        writeSkill(NodePath.join(project, ".agents"), "agent-side", "Agent side"),
      );
      yield* Effect.promise(() =>
        writeSkill(NodePath.join(project, ".claude"), "claude-side", "Claude side"),
      );

      const result = yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.scan({ projectRoots: [{ path: project, title: "Project" }] }),
      );

      expect(
        result.skills
          .filter((skill) => skill.origin === "project")
          .map((skill) => skill.name)
          .sort(),
      ).toEqual(["Agent side", "Claude side"]);
    }),
  );

  it.effect("drops a network path the environment does not know, and scans a project on one", () =>
    Effect.gen(function* () {
      const local = yield* Effect.promise(() => makeProject("local"));
      const made = yield* networkSpelling(yield* Effect.promise(() => makeProject("made-up")));
      const share = yield* networkSpelling(yield* Effect.promise(() => makeProject("share")));

      const names = yield* scanProjects(
        [local, share],
        [
          { path: made, title: "Made up" },
          { path: share, title: "Share" },
        ],
      );

      expect(names).toEqual(["share"]);
    }),
  );

  it.effect("lists skills and MCP servers configured directly in a harness", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, "data");
      yield* Effect.promise(() =>
        writeSkill(NodePath.join(home, ".config", "kilo"), "kilo-only", "Kilo only"),
      );
      yield* Effect.promise(() =>
        writeSkill(NodePath.join(home, ".agents"), "find-skills", "Find skills"),
      );
      yield* Effect.promise(() =>
        writeFile(
          NodePath.join(home, ".config", "kilo", "kilo.jsonc"),
          '{\n  // harness server\n  "mcpServers": { "forma": { "command": ["npx", "forma"] } },\n}',
        ),
      );
      yield* Effect.promise(() =>
        writeFile(
          NodePath.join(home, ".config", "opencode", "opencode.json"),
          JSON.stringify({ mcp: { rea: { type: "local", command: ["rea"] } } }),
        ),
      );

      const result = yield* withScanner(home, dataDirectory, [], (scanner) =>
        scanner.scan({ projectRoots: [] }),
      );

      const harnessSkills = result.skills
        .filter((skill) => skill.origin === "harness")
        .map((skill) => skill.name)
        .sort();
      expect(harnessSkills).toEqual(["Find skills", "Kilo only"]);
      expect(
        result.mcpServers
          .filter((server) => server.origin === "harness")
          .map((server) => [server.name, server.source]),
      ).toEqual([
        ["forma", "Kilo Code"],
        ["rea", "OpenCode"],
      ]);
    }),
  );
});

describe("AgentAssetsScanner.installSkill", () => {
  const projectSkills = (root: string) => NodePath.join(root, ".claude", "skills");

  async function writeSkillAt(
    skillsDirectory: string,
    folder: string,
    name: string,
  ): Promise<string> {
    const directory = NodePath.join(skillsDirectory, folder);
    await writeFile(NodePath.join(directory, "SKILL.md"), `---\nname: ${name}\n---\n`);
    return directory;
  }

  const install = (
    homeDirectory: string,
    dataDirectory: string,
    knownWorkspaceRoots: ReadonlyArray<string>,
    directory: string,
    projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
  ) =>
    withScanner(homeDirectory, dataDirectory, knownWorkspaceRoots, (scanner) =>
      scanner.installSkill(directory, projectRoots),
    );

  it.effect("installs a skill the scanner reported for a registered project", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skill = yield* Effect.promise(() =>
        writeSkillAt(projectSkills(project), "alpha", "Alpha"),
      );

      const result = yield* install(home, dataDirectory, [project], `${skill}${NodePath.sep}`);

      expect(result.skills.map((candidate) => candidate.slug)).toContain("alpha");
      expect(
        (yield* Effect.promise(() => listLibrarySkills(dataDirectory))).map((entry) => entry.name),
      ).toEqual(["alpha"]);
    }),
  );

  it.effect("copies a harness skill into the shared library from Settings", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const harnessSkill = yield* Effect.promise(() =>
        writeSkillAt(NodePath.join(home, ".config", "kilo", "skills"), "kilo-only", "Kilo only"),
      );

      const result = yield* install(home, dataDirectory, [], harnessSkill);

      expect(result.skills.map((candidate) => candidate.slug)).toContain("kilo-only");
      expect(
        (yield* Effect.promise(() => listLibrarySkills(dataDirectory))).map((entry) => entry.name),
      ).toEqual(["kilo-only"]);
    }),
  );

  it.effect("returns project skills and MCP servers after an import when given the roots", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skill = yield* Effect.promise(() =>
        writeSkillAt(projectSkills(project), "alpha", "Alpha"),
      );
      yield* Effect.promise(() =>
        writeFile(
          NodePath.join(project, ".mcp.json"),
          JSON.stringify({ mcpServers: { local: { command: "node" } } }),
        ),
      );

      const result = yield* install(home, dataDirectory, [project], skill, [
        { path: project, title: "Project 1" },
      ]);

      expect(result.skills.map((candidate) => [candidate.slug, candidate.origin])).toEqual([
        ["alpha", "library"],
        ["alpha", "project"],
      ]);
      expect(result.mcpServers.map((server) => [server.name, server.origin])).toEqual([
        ["local", "project"],
      ]);
    }),
  );

  it.effect("links a library skill into ~/.agents/skills for every harness", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skillsDirectory = NodePath.join(project, ".claude");
      yield* Effect.promise(() => writeSkill(skillsDirectory, "alpha", "Alpha"));

      yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.installSkill(NodePath.join(skillsDirectory, "skills", "alpha")),
      );
      const linked = NodePath.join(home, ".agents", "skills", "alpha");
      expect((yield* Effect.promise(() => NodeFSP.lstat(linked))).isSymbolicLink()).toBe(true);
      expect(yield* Effect.promise(() => NodeFSP.realpath(linked))).toBe(
        NodePath.join(dataDirectory, "library", "skills", "alpha"),
      );

      yield* withScanner(home, dataDirectory, [project], (scanner) => scanner.removeSkill("alpha"));
      expect(
        yield* Effect.promise(() =>
          NodeFSP.lstat(linked).then(
            () => true,
            () => false,
          ),
        ),
      ).toBe(false);
    }),
  );

  it.effect("installs a project skill that lives on a network share", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      yield* Effect.promise(() => writeSkillAt(projectSkills(project), "shared", "Shared"));
      const share = yield* networkSpelling(project);
      const shareSkill = NodePath.join(share, ".claude", "skills", "shared");

      const result = yield* install(home, dataDirectory, [share], shareSkill);

      expect(result.skills.map((candidate) => candidate.slug)).toContain("shared");
    }),
  );

  it.effect("refuses a local folder the environment did not offer", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const loose = yield* Effect.promise(() => makeRoot());
      const skill = yield* Effect.promise(() => writeSkillAt(loose, "loose", "Loose"));

      const error = yield* install(home, dataDirectory, [], skill).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
      expect(yield* Effect.promise(() => listLibrarySkills(dataDirectory))).toEqual([]);
    }),
  );

  it.effect("refuses a project skill entry that links outside the project", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const elsewhere = yield* Effect.promise(() => makeRoot());
      const target = yield* Effect.promise(() => writeSkillAt(elsewhere, "private", "Private"));
      const entry = NodePath.join(projectSkills(project), "private");
      yield* Effect.promise(async () => {
        await NodeFSP.mkdir(projectSkills(project), { recursive: true });
        await NodeFSP.symlink(target, entry, "junction");
      });

      const error = yield* install(home, dataDirectory, [project], entry).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
      expect(yield* Effect.promise(() => listLibrarySkills(dataDirectory))).toEqual([]);
    }),
  );

  it.effect("refuses a network folder the environment did not offer", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const loose = yield* Effect.promise(() => makeRoot());
      yield* Effect.promise(() => writeSkillAt(loose, "loose", "Loose"));
      const madeUp = yield* networkSpelling(loose);
      const skill = NodePath.join(madeUp, "loose");

      const error = yield* install(home, dataDirectory, [], skill).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
      expect(yield* Effect.promise(() => listLibrarySkills(dataDirectory))).toEqual([]);
    }),
  );

  it.effect("refuses a folder inside a registered project but outside its skills directory", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skill = yield* Effect.promise(() =>
        writeSkillAt(NodePath.join(project, "docs"), "secret", "Secret"),
      );

      const error = yield* install(home, dataDirectory, [project], skill).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
    }),
  );
});

describe("AgentAssetsScanner.removeSkill", () => {
  it.effect("removes a library skill by the slug the scan reports", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skillsDirectory = NodePath.join(project, ".claude");
      yield* Effect.promise(() => writeSkill(skillsDirectory, "alpha", "Alpha"));
      const installed = yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.installSkill(NodePath.join(skillsDirectory, "skills", "alpha")),
      );
      expect(installed.skills.map((skill) => skill.slug)).toContain("alpha");

      const result = yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.removeSkill("alpha"),
      );

      expect(result.skills.map((skill) => skill.slug)).not.toContain("alpha");
      expect(yield* Effect.promise(() => listLibrarySkills(dataDirectory))).toEqual([]);
    }),
  );

  it.effect("clears the Marketplace record of a skill removed from Settings", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const library = NodePath.join(dataDirectory, "library");
      yield* Effect.promise(() => writeSkill(library, "code-review", "Code Review"));
      const statePath = NodePath.join(library, "marketplace-state.json");
      const record = { itemId: "skill:code-review", version: "1.0.0" };
      yield* Effect.promise(() =>
        writeFile(
          statePath,
          JSON.stringify({ version: 1, installations: { "skill:code-review": record } }),
        ),
      );

      yield* withScanner(home, dataDirectory, [], (scanner) => scanner.removeSkill("code-review"));

      const state = JSON.parse(
        yield* Effect.promise(() => NodeFSP.readFile(statePath, "utf8")),
      ) as { installations: Record<string, unknown> };
      expect(state.installations).toEqual({});
      expect(yield* Effect.promise(() => listLibrarySkills(dataDirectory))).toEqual([]);
    }),
  );

  it.effect("fails when the slug is not in the library", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");

      const error = yield* withScanner(home, dataDirectory, [], (scanner) =>
        scanner.removeSkill("missing"),
      ).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
    }),
  );
});

describe("AgentAssetsScanner.removeMcpServer", () => {
  const writeLibraryMcp = async (dataDirectory: string) => {
    const mcpPath = NodePath.join(dataDirectory, "library", "mcp.json");
    await writeFile(
      mcpPath,
      JSON.stringify({
        mcpServers: {
          "sequential-thinking": {
            command: "npx",
            args: ["-y", "@modelcontextprotocol/server-sequential-thinking"],
          },
          memory: { command: "npx", args: ["-y", "@modelcontextprotocol/server-memory"] },
        },
      }),
    );
    return mcpPath;
  };

  it.effect("removes a library MCP server from mcp.json and clears its Marketplace record", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const mcpPath = yield* Effect.promise(() => writeLibraryMcp(dataDirectory));
      const statePath = NodePath.join(dataDirectory, "library", "marketplace-state.json");
      yield* Effect.promise(() =>
        writeFile(
          statePath,
          JSON.stringify({
            version: 1,
            installations: {
              "mcp:sequential-thinking": { itemId: "mcp:sequential-thinking", version: "1.0.0" },
            },
          }),
        ),
      );

      const result = yield* withScanner(home, dataDirectory, [], (scanner) =>
        scanner.removeMcpServer("sequential-thinking"),
      );

      expect(result.mcpServers.map((server) => server.name)).toEqual(["memory"]);
      const written = JSON.parse(
        yield* Effect.promise(() => NodeFSP.readFile(mcpPath, "utf8")),
      ) as {
        mcpServers: Record<string, unknown>;
      };
      expect(Object.keys(written.mcpServers)).toEqual(["memory"]);
      const state = JSON.parse(
        yield* Effect.promise(() => NodeFSP.readFile(statePath, "utf8")),
      ) as { installations: Record<string, unknown> };
      expect(state.installations).toEqual({});
    }),
  );

  it.effect("fails when the server is not in the library file", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      yield* Effect.promise(() => writeLibraryMcp(dataDirectory));

      const error = yield* withScanner(home, dataDirectory, [], (scanner) =>
        scanner.removeMcpServer("missing"),
      ).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
    }),
  );
});

describe("AgentAssetsScanner.setMcpServerEnabled", () => {
  it.effect("toggles the disabled flag in the library mcp.json", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const mcpPath = NodePath.join(dataDirectory, "library", "mcp.json");
      yield* Effect.promise(() =>
        writeFile(
          mcpPath,
          JSON.stringify({
            mcpServers: {
              memory: { command: "npx", args: ["-y", "@modelcontextprotocol/server-memory"] },
            },
          }),
        ),
      );

      const disabled = yield* withScanner(home, dataDirectory, [], (scanner) =>
        scanner.setMcpServerEnabled("memory", false),
      );
      expect(disabled.mcpServers.find((server) => server.name === "memory")?.disabled).toBe(true);

      const enabled = yield* withScanner(home, dataDirectory, [], (scanner) =>
        scanner.setMcpServerEnabled("memory", true),
      );
      expect(enabled.mcpServers.find((server) => server.name === "memory")?.disabled).toBe(false);
    }),
  );
});

describe("AgentAssetsScanner.updateSkill", () => {
  it.effect("replaces a library skill with an edited project folder", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skillsDirectory = NodePath.join(project, ".claude");
      yield* Effect.promise(() => writeSkill(skillsDirectory, "alpha", "Alpha", "First version"));
      yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.installSkill(NodePath.join(skillsDirectory, "skills", "alpha")),
      );

      yield* Effect.promise(() => writeSkill(skillsDirectory, "alpha", "Alpha", "Second version"));
      const result = yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.updateSkill("alpha", NodePath.join(skillsDirectory, "skills", "alpha")),
      );

      const updated = result.skills.find((skill) => skill.slug === "alpha");
      expect(updated?.description).toBe("Second version");
      const library = yield* Effect.promise(() => listLibrarySkills(dataDirectory));
      expect(library.map((skill) => skill.name)).toEqual(["alpha"]);
      expect(
        yield* Effect.promise(() =>
          NodeFSP.readFile(NodePath.join(library[0]!.directory, "SKILL.md"), "utf8"),
        ),
      ).toContain("Second version");
    }),
  );

  it.effect("refuses an unknown slug", () =>
    Effect.gen(function* () {
      const home = yield* Effect.promise(() => makeRoot());
      const dataDirectory = NodePath.join(home, ".t3");
      const project = yield* Effect.promise(() => makeRoot());
      const skillsDirectory = NodePath.join(project, ".claude");
      yield* Effect.promise(() => writeSkill(skillsDirectory, "alpha", "Alpha"));

      const error = yield* withScanner(home, dataDirectory, [project], (scanner) =>
        scanner.updateSkill("missing", NodePath.join(skillsDirectory, "skills", "alpha")),
      ).pipe(Effect.flip);

      expect(error).toBeInstanceOf(AgentAssetsError);
    }),
  );
});

describe("windowsStdioServerConfig", () => {
  it("wraps npx and npm in cmd.exe for Claude Code on Windows", () => {
    const npx = {
      type: "stdio" as const,
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-memory"],
      env: { TOKEN: "x" },
    };

    expect(AgentAssetsScanner.windowsStdioServerConfig("win32", npx)).toEqual({
      ...npx,
      command: "cmd.exe",
      args: ["/c", "npx", "-y", "@modelcontextprotocol/server-memory"],
    });
    expect(
      AgentAssetsScanner.windowsStdioServerConfig("win32", { ...npx, command: "npm" }).command,
    ).toBe("cmd.exe");
    expect(AgentAssetsScanner.windowsStdioServerConfig("linux", npx)).toBe(npx);
  });

  it("leaves other commands alone on every platform", () => {
    const node = { type: "stdio" as const, command: "node", args: ["server.js"] };
    expect(AgentAssetsScanner.windowsStdioServerConfig("win32", node)).toBe(node);
  });
});

describe("readLibraryMcpServerSelection", () => {
  async function libraryWith(installations: Record<string, unknown>) {
    const home = await makeRoot();
    const dataDirectory = NodePath.join(home, ".t3");
    const library = NodePath.join(dataDirectory, "library");
    await writeFile(
      NodePath.join(library, "mcp.json"),
      JSON.stringify({
        mcpServers: {
          github: { command: "node", args: ["github.js"] },
          handmade: { url: "https://handmade.example/mcp" },
        },
      }),
    );
    await writeFile(
      NodePath.join(library, "marketplace-state.json"),
      JSON.stringify({ version: 1, installations }),
    );
    return library;
  }

  const mcpInstallation = (overrides: Record<string, unknown>) => ({
    itemId: "mcp:github",
    enabled: true,
    scope: "global",
    projectIds: [],
    agentIds: [],
    tools: [],
    ...overrides,
  });

  it("names the tools the Marketplace turned off", async () => {
    const libraryDirectory = await libraryWith({
      "mcp:github": mcpInstallation({
        tools: [
          { name: "create_issue", enabled: false },
          { name: "list_issues", enabled: true },
        ],
      }),
    });

    const selection = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      projectId: "project-b",
    });

    expect(Object.keys(selection.servers)).toEqual(["github", "handmade"]);
    expect(selection.disallowedTools).toEqual(["mcp__github__create_issue"]);
  });

  it("leaves out a server scoped to another project", async () => {
    const libraryDirectory = await libraryWith({
      "mcp:github": mcpInstallation({ scope: "project", projectIds: ["project-a"] }),
    });

    const inScope = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      projectId: "project-a",
    });
    const outOfScope = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      projectId: "project-b",
    });

    expect(Object.keys(inScope.servers)).toEqual(["github", "handmade"]);
    expect(Object.keys(outOfScope.servers)).toEqual(["handmade"]);
    expect(outOfScope.disallowedTools).toEqual([]);
  });

  it("leaves out a server scoped to another agent", async () => {
    const libraryDirectory = await libraryWith({
      "mcp:github": mcpInstallation({ scope: "agent", agentIds: ["provider-a"] }),
    });

    const matching = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      providerInstanceId: "provider-a",
    });
    const other = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      providerInstanceId: "provider-b",
    });
    const byProfile = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      agentProfileId: "provider-a",
    });

    expect(Object.keys(matching.servers)).toEqual(["github", "handmade"]);
    expect(Object.keys(other.servers)).toEqual(["handmade"]);
    expect(Object.keys(byProfile.servers)).toEqual(["github", "handmade"]);
  });

  it("leaves out a disabled installation and keeps servers with no record", async () => {
    const libraryDirectory = await libraryWith({
      "mcp:github": mcpInstallation({ enabled: false }),
    });

    const selection = await AgentAssetsScanner.readLibraryMcpServerSelection(libraryDirectory, {
      projectId: "project-a",
    });

    expect(Object.keys(selection.servers)).toEqual(["handmade"]);
  });
});
