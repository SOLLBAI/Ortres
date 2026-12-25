// @effect-diagnostics nodeBuiltinImport:off -- Read-only disk scan of the app's own library.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import {
  AgentAssetsError,
  type AgentAssetMcpServer,
  type AgentAssetSkill,
  type AgentAssetsProjectRoot,
  type AgentAssetsResult,
} from "@ortres/contracts";
import {
  forgetMarketplaceMcpInstallation,
  forgetMarketplaceSkillInstallation,
  marketplaceInstallationAppliesToSession,
  readMarketplaceMcpInstallations,
  type MarketplaceMcpSessionScope,
} from "@ortres/provider-core/server/mcpScope";
import * as HostProcess from "@ortres/shared/HostProcess";
import { normalizeProjectPathForComparison } from "@ortres/shared/path";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import { withLibraryWritePermit } from "./LibraryWritePermit.ts";
import {
  importLibrarySkill,
  isPathInside,
  librarySkillsDirectory,
  listLibrarySkills,
  parseSkillFrontmatter,
  removeLibrarySkill,
  syncSkillsToDirectory,
} from "./SkillLibrary.ts";

const SKILL_FILE_NAME = "SKILL.md";
const MAX_NAME_LENGTH = 200;
const LIBRARY_SOURCE = "Ortres library";
const MCP_FILE_NAME = "mcp.json";

export interface AgentAssetsScanInput {
  readonly homeDirectory: string;
  /** Project folders whose own `.claude/skills` and `.mcp.json` are listed as well. */
  readonly projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>;
  /** Defaults to ORTRES_HOME or the `.t3` folder in the home directory. */
  readonly dataDirectory?: string;
  /** ISO timestamp for the result; the caller owns the clock. */
  readonly now: string;
}

function bounded(value: string): string {
  return value.trim().slice(0, MAX_NAME_LENGTH);
}

export function dataDirectoryOf(
  input: Pick<AgentAssetsScanInput, "homeDirectory" | "dataDirectory">,
): string {
  const configured = input.dataDirectory?.trim();
  if (configured !== undefined && configured !== "") return configured;
  // An empty ORTRES_HOME is a server started without one: fall back, never use a cwd-relative path.
  const fromEnv = process.env.ORTRES_HOME?.trim();
  if (fromEnv !== undefined && fromEnv !== "") return fromEnv;
  const legacyHome = process.env.ORTRES_LEGACY_HOME?.trim();
  return legacyHome !== undefined && legacyHome !== ""
    ? legacyHome
    : NodePath.join(input.homeDirectory, ".ortres");
}

async function readFileOrNull(path: string): Promise<string | null> {
  try {
    return await NodeFSP.readFile(path, "utf8");
  } catch {
    return null;
  }
}

/** JSON with the comments and trailing commas JSONC and harness configs allow. */
function parseJsonOrJsonc(contents: string): unknown {
  const stripped = contents
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/(^|[^:])\/\/.*$/gm, "$1")
    .replace(/,\s*([}\]])/g, "$1");
  try {
    return JSON.parse(stripped);
  } catch {
    return null;
  }
}

/** Skills a harness keeps for itself. The library links into the global folders. */
function harnessSkillDirectories(
  homeDirectory: string,
): ReadonlyArray<{ readonly name: string; readonly directory: string }> {
  return [
    { name: "Kilo Code", directory: NodePath.join(homeDirectory, ".config", "kilo", "skills") },
    { name: "Agent skills", directory: NodePath.join(homeDirectory, ".agents", "skills") },
    { name: "Claude Code", directory: NodePath.join(homeDirectory, ".claude", "skills") },
    {
      name: "OpenCode",
      directory: NodePath.join(homeDirectory, ".config", "opencode", "skills"),
    },
  ];
}

/** MCP servers declared directly in a harness's own configuration file. */
function harnessMcpFiles(
  homeDirectory: string,
): ReadonlyArray<{ readonly name: string; readonly path: string }> {
  return [
    { name: "Kilo Code", path: NodePath.join(homeDirectory, ".config", "kilo", "kilo.jsonc") },
    { name: "Claude Code", path: NodePath.join(homeDirectory, ".claude.json") },
    {
      name: "OpenCode",
      path: NodePath.join(homeDirectory, ".config", "opencode", "opencode.json"),
    },
  ];
}

async function exists(path: string): Promise<boolean> {
  try {
    await NodeFSP.access(path);
    return true;
  } catch {
    return false;
  }
}

async function scanSkillDirectory(
  root: string,
  source: string = LIBRARY_SOURCE,
  origin: "library" | "project" | "harness" = "library",
): Promise<ReadonlyArray<AgentAssetSkill>> {
  let entries;
  try {
    entries = await NodeFSP.readdir(root, { withFileTypes: true });
  } catch {
    return [];
  }
  const skills: AgentAssetSkill[] = [];
  for (const entry of entries) {
    // The CLI links skill folders into harnesses, so a library folder may be a junction.
    if (!entry.isDirectory() && !entry.isSymbolicLink()) continue;
    const directory = NodePath.join(root, entry.name);
    const contents = await readFileOrNull(NodePath.join(directory, SKILL_FILE_NAME));
    if (contents === null) continue;
    const frontmatter = parseSkillFrontmatter(contents);
    skills.push({
      name: bounded(frontmatter.name ?? entry.name) || entry.name,
      slug: bounded(entry.name) || entry.name,
      description: frontmatter.description?.trim() ? bounded(frontmatter.description) : null,
      directory,
      source,
      origin,
    });
  }
  return skills.sort((left, right) => left.name.localeCompare(right.name));
}

function stringValue(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? bounded(value) : null;
}

function readMcpEntries(value: unknown, seen: Set<string>): AgentAssetMcpServer[] {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return [];
  const servers: AgentAssetMcpServer[] = [];
  for (const [rawName, rawEntry] of Object.entries(value)) {
    const name = bounded(rawName);
    if (name === "" || seen.has(name.toLowerCase())) continue;
    const entry =
      rawEntry !== null && typeof rawEntry === "object" && !Array.isArray(rawEntry)
        ? (rawEntry as Record<string, unknown>)
        : {};
    seen.add(name.toLowerCase());
    const commandValue = entry.command;
    const command =
      stringValue(commandValue) ??
      (Array.isArray(commandValue) ? commandValue.map(String).join(" ") : null);
    servers.push({
      name,
      command,
      url: stringValue(entry.url) ?? stringValue(entry.serverUrl) ?? stringValue(entry.endpoint),
      transport: stringValue(entry.type) ?? stringValue(entry.transport),
      disabled: entry.disabled === true,
      source: LIBRARY_SOURCE,
      origin: "library",
      path: "",
    });
  }
  return servers;
}

function readLibraryMcpServers(contents: string): AgentAssetMcpServer[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(contents);
  } catch {
    return [];
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return [];
  const record = parsed as Record<string, unknown>;
  const seen = new Set<string>();
  return [
    ...readMcpEntries(record.mcpServers, seen),
    ...readMcpEntries(record.mcp, seen),
    ...readMcpEntries(record.servers, seen),
  ].sort((left, right) => left.name.localeCompare(right.name));
}

/** Project skills live in `<project>/.agents/skills` and `<project>/.claude/skills`; MCP servers in `<project>/.mcp.json`. */
async function scanProjectAssets(
  root: AgentAssetsProjectRoot,
  scannedPaths: string[],
): Promise<{ skills: AgentAssetSkill[]; mcpServers: AgentAssetMcpServer[] }> {
  const source = bounded(`Project · ${root.title}`) || "Project";
  const skills: AgentAssetSkill[] = [];
  const seen = new Set<string>();
  for (const relative of [NodePath.join(".agents", "skills"), NodePath.join(".claude", "skills")]) {
    const skillsDirectory = NodePath.join(root.path, relative);
    const found = await scanSkillDirectory(skillsDirectory, source, "project");
    for (const skill of found) {
      const key = `${skill.slug}:${skill.name}`.toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      skills.push(skill);
    }
    if (found.length > 0) scannedPaths.push(skillsDirectory);
  }
  const mcpPath = NodePath.join(root.path, ".mcp.json");
  const contents = await readFileOrNull(mcpPath);
  const mcpServers =
    contents === null
      ? []
      : readLibraryMcpServers(contents).map((server) => ({
          ...server,
          source,
          origin: "project" as const,
          path: mcpPath,
        }));
  if (mcpServers.length > 0) scannedPaths.push(mcpPath);
  return { skills, mcpServers };
}

export async function scanAgentAssets(input: AgentAssetsScanInput): Promise<AgentAssetsResult> {
  const skillsDirectory = librarySkillsDirectory(dataDirectoryOf(input));
  const scannedPaths: string[] = [];
  const skills = [...(await scanSkillDirectory(skillsDirectory))];
  if (skills.length > 0) scannedPaths.push(skillsDirectory);

  const mcpPath = NodePath.join(dataDirectoryOf(input), "library", MCP_FILE_NAME);
  let mcpServers: AgentAssetMcpServer[] = [];
  if (await exists(mcpPath)) {
    const contents = await readFileOrNull(mcpPath);
    if (contents !== null) {
      mcpServers = readLibraryMcpServers(contents).map((server) => ({
        ...server,
        path: mcpPath,
      }));
      if (mcpServers.length > 0) scannedPaths.push(mcpPath);
    }
  }

  const seenProjects = new Set<string>();
  for (const root of input.projectRoots ?? []) {
    const key = NodePath.resolve(root.path).toLowerCase();
    if (seenProjects.has(key)) continue;
    seenProjects.add(key);
    const project = await scanProjectAssets(root, scannedPaths);
    skills.push(...project.skills);
    mcpServers.push(...project.mcpServers);
  }

  // Assets configured directly in a harness are shown too, marked by harness, so they can be
  // moved into the shared library. Links the library owns are skipped here.
  const libraryReal = await NodeFSP.realpath(skillsDirectory).catch(() => null);
  for (const harness of harnessSkillDirectories(input.homeDirectory)) {
    for (const skill of await scanSkillDirectory(harness.directory, harness.name, "harness")) {
      const real = await NodeFSP.realpath(skill.directory).catch(() => null);
      if (
        libraryReal !== null &&
        real !== null &&
        (real === libraryReal || isPathInside(libraryReal, real))
      ) {
        continue;
      }
      skills.push(skill);
    }
    if (await exists(harness.directory)) scannedPaths.push(harness.directory);
  }
  for (const harness of harnessMcpFiles(input.homeDirectory)) {
    const contents = await readFileOrNull(harness.path);
    if (contents === null) continue;
    const parsed = parseJsonOrJsonc(contents);
    if (parsed === null) continue;
    const servers = readLibraryMcpServers(JSON.stringify(parsed)).map((server) => ({
      ...server,
      source: harness.name,
      origin: "harness" as const,
      path: harness.path,
    }));
    if (servers.length > 0) {
      mcpServers.push(...servers);
      scannedPaths.push(harness.path);
    }
  }

  return {
    skills,
    mcpServers,
    libraryPath: NodePath.join(dataDirectoryOf(input), "library"),
    scannedAt: input.now,
    scannedPaths,
  };
}

async function isOfferedSkillDirectory(input: {
  readonly directory: string;
  readonly libraryDirectory: string;
  readonly projectRoots: ReadonlyArray<string>;
  readonly harnessDirectories: ReadonlyArray<string>;
}): Promise<boolean> {
  const resolved = NodePath.resolve(input.directory);
  const parent = normalizedPath(NodePath.dirname(resolved));
  // Each skills directory with the folder its skills must stay inside.
  const skillRoots = [
    { skills: input.libraryDirectory, boundary: input.libraryDirectory },
    ...input.projectRoots.map((root) => ({
      skills: NodePath.join(root, ".claude", "skills"),
      boundary: root,
    })),
    ...input.harnessDirectories.map((directory) => ({
      skills: directory,
      boundary: directory,
    })),
  ];
  // The client may only name a folder the scanner can report: a direct child of the library, a
  // registered project's skills directory, or a harness skills directory.
  const offeredBy = skillRoots.find((root) => normalizedPath(root.skills) === parent);
  if (offeredBy === undefined) return false;
  const entry = await NodeFSP.lstat(resolved).catch(() => null);
  if (entry === null || (!entry.isDirectory() && !entry.isSymbolicLink())) return false;
  if (entry.isSymbolicLink()) {
    const [target, boundary] = await Promise.all([
      NodeFSP.realpath(resolved).catch(() => null),
      NodeFSP.realpath(offeredBy.boundary).catch(() => null),
    ]);
    if (target === null || boundary === null || !isPathInside(boundary, target)) return false;
  }
  return (await readFileOrNull(NodePath.join(resolved, SKILL_FILE_NAME))) !== null;
}

function normalizedPath(value: string): string {
  return normalizeProjectPathForComparison(NodePath.resolve(value));
}

export class AgentAssetsScanner extends Context.Service<
  AgentAssetsScanner,
  {
    readonly scan: (input?: {
      readonly projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>;
    }) => Effect.Effect<AgentAssetsResult>;
    readonly installSkill: (
      directory: string,
      projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
    ) => Effect.Effect<AgentAssetsResult, AgentAssetsError>;
    /** Removes a library skill by the folder name the scan reported as its slug. */
    readonly removeSkill: (
      slug: string,
      projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
    ) => Effect.Effect<AgentAssetsResult, AgentAssetsError>;
    /** Removes a library MCP server from the library `mcp.json` by its scan-reported name. */
    readonly removeMcpServer: (
      name: string,
      projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
    ) => Effect.Effect<AgentAssetsResult, AgentAssetsError>;
    /** Sets one library MCP server's `disabled` flag in the library `mcp.json`. */
    readonly setMcpServerEnabled: (
      name: string,
      enabled: boolean,
      projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
    ) => Effect.Effect<AgentAssetsResult, AgentAssetsError>;
    /** Replaces a library skill with the contents of another offered skill folder. */
    readonly updateSkill: (
      slug: string,
      directory: string,
      projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
    ) => Effect.Effect<AgentAssetsResult, AgentAssetsError>;
  }
>()("ortres/agentAssets/AgentAssetsScanner") {}

export function makeLayer(
  options: {
    readonly homeDirectory?: string;
    readonly dataDirectory?: string;
  } = {},
) {
  return Layer.effect(
    AgentAssetsScanner,
    Effect.gen(function* () {
      const homeDirectory = options.homeDirectory ?? NodeOS.homedir();
      const dataDirectory = options.dataDirectory ?? dataDirectoryOf({ homeDirectory });
      // Harnesses that do not take the library plugin (Kilo, OpenCode, Codex) read this folder.
      const agentsSkillsDirectory = NodePath.join(homeDirectory, ".agents", "skills");
      const syncSkills = () =>
        syncSkillsToDirectory({
          baseDirectory: dataDirectory,
          targetDirectory: agentsSkillsDirectory,
        });
      // Link the library once at startup, then after every mutation below.
      yield* Effect.promise(() => syncSkills()).pipe(Effect.catchCause(() => Effect.void));
      const projectStore = yield* ProjectStore.ProjectStoreV2;
      const scan = Effect.fn("AgentAssetsScanner.scan")(function* (input?: {
        readonly projectRoots?: ReadonlyArray<AgentAssetsProjectRoot>;
      }) {
        const now = DateTime.formatIso(yield* DateTime.now);
        const requested = input?.projectRoots ?? [];
        // A client names projects; only the environment's own roots are read, never the path as sent,
        // so a stale root or a path (or network host) the client made up is dropped.
        const projects =
          requested.length === 0
            ? []
            : yield* projectStore.listShells().pipe(Effect.orElseSucceed(() => []));
        const known = new Map(
          projects.map(
            (project) =>
              [
                normalizeProjectPathForComparison(project.workspaceRoot),
                { path: project.workspaceRoot, title: project.title },
              ] as const,
          ),
        );
        const projectRoots = requested.flatMap((root) => {
          const project = known.get(normalizeProjectPathForComparison(root.path));
          return project === undefined ? [] : [project];
        });
        return yield* Effect.promise(() =>
          scanAgentAssets({ homeDirectory, dataDirectory, now, projectRoots }),
        );
      });
      const installSkill = Effect.fn("AgentAssetsScanner.installSkill")(function* (
        directory: string,
        requestedRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
      ) {
        const projects = yield* projectStore.listShells().pipe(Effect.orElseSucceed(() => []));
        const offered = yield* Effect.promise(() =>
          isOfferedSkillDirectory({
            directory,
            libraryDirectory: librarySkillsDirectory(dataDirectory),
            projectRoots: projects.map((project) => project.workspaceRoot),
            harnessDirectories: harnessSkillDirectories(homeDirectory).map((h) => h.directory),
          }),
        );
        if (!offered) {
          return yield* new AgentAssetsError({
            detail:
              "That folder was not offered by this environment. Choose a skill from a registered project or the app library.",
          });
        }
        yield* Effect.tryPromise({
          try: async () => {
            await importLibrarySkill({
              baseDirectory: dataDirectory,
              sourceDirectory: NodePath.resolve(directory),
            });
            await syncSkills();
          },
          catch: (cause) =>
            new AgentAssetsError({
              detail: cause instanceof Error ? cause.message : String(cause),
            }),
        });
        return yield* scan({ projectRoots: requestedRoots ?? [] });
      }, withLibraryWritePermit);
      const findLibrarySkill = (slug: string) =>
        Effect.promise(async () => {
          const skills = await listLibrarySkills(dataDirectory);
          return skills.find((skill) => skill.name === slug) ?? null;
        });
      const removeSkill = Effect.fn("AgentAssetsScanner.removeSkill")(function* (
        slug: string,
        requestedRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
      ) {
        const skill = yield* findLibrarySkill(slug);
        if (skill === null) {
          return yield* new AgentAssetsError({
            detail: `No skill named ${slug} is in the app library. Refresh and try again.`,
          });
        }
        const removed = yield* Effect.promise(() =>
          removeLibrarySkill({
            baseDirectory: dataDirectory,
            name: skill.name,
            exactName: true,
          }),
        );
        if (!removed) {
          return yield* new AgentAssetsError({
            detail: `Could not remove ${slug} from the app library.`,
          });
        }
        yield* Effect.promise(() => syncSkills());
        // The folder is gone, so any Marketplace record for it is stale: drop it, or
        // Marketplace keeps showing the skill installed (and could later uninstall a
        // same-named skill the user adds themselves).
        yield* Effect.promise(() =>
          forgetMarketplaceSkillInstallation(NodePath.join(dataDirectory, "library"), skill.name),
        );
        return yield* scan({ projectRoots: requestedRoots ?? [] });
      }, withLibraryWritePermit);
      /**
       * Rewrites the library `mcp.json` through `mutate`. A missing or unreadable file is
       * refused, so a hand-edited syntax error is never silently replaced with an empty file.
       */
      const editLibraryMcpConfigFile = async (
        name: string,
        mutate: (entry: Record<string, unknown>) => Record<string, unknown> | null,
      ): Promise<"edited" | "missing" | "unreadable"> => {
        const mcpPath = NodePath.join(dataDirectory, "library", MCP_FILE_NAME);
        const raw = await readFileOrNull(mcpPath);
        if (raw === null) return "missing";
        let parsed: unknown;
        try {
          parsed = JSON.parse(raw) as unknown;
        } catch {
          return "unreadable";
        }
        if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
          return "unreadable";
        }
        const record = parsed as Record<string, unknown>;
        for (const section of ["mcpServers", "mcp", "servers"]) {
          const entries = record[section];
          if (entries === null || typeof entries !== "object" || Array.isArray(entries)) continue;
          const sectionRecord = entries as Record<string, unknown>;
          const entry = sectionRecord[name];
          if (entry === undefined) continue;
          const entryRecord =
            entry !== null && typeof entry === "object" && !Array.isArray(entry)
              ? (entry as Record<string, unknown>)
              : {};
          const next = mutate(entryRecord);
          if (next === null) delete sectionRecord[name];
          else sectionRecord[name] = next;
          await NodeFSP.writeFile(mcpPath, JSON.stringify(record), "utf8");
          return "edited";
        }
        return "missing";
      };
      const editLibraryMcpConfig = Effect.fn("AgentAssetsScanner.editLibraryMcpConfig")(function* (
        name: string,
        mutate: (entry: Record<string, unknown>) => Record<string, unknown> | null,
      ) {
        const outcome = yield* Effect.promise(() => editLibraryMcpConfigFile(name, mutate));
        if (outcome === "unreadable") {
          return yield* new AgentAssetsError({
            detail: "The library's mcp.json is unreadable and cannot be edited.",
          });
        }
        if (outcome === "missing") {
          return yield* new AgentAssetsError({
            detail: `No MCP server named ${name} is in the app library. Refresh and try again.`,
          });
        }
      });
      const removeMcpServer = Effect.fn("AgentAssetsScanner.removeMcpServer")(function* (
        name: string,
        requestedRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
      ) {
        yield* editLibraryMcpConfig(name, () => null);
        // The entry is gone, so any Marketplace record for it is stale: drop it.
        yield* Effect.promise(() =>
          forgetMarketplaceMcpInstallation(NodePath.join(dataDirectory, "library"), name),
        );
        return yield* scan({ projectRoots: requestedRoots ?? [] });
      }, withLibraryWritePermit);
      const setMcpServerEnabled = Effect.fn("AgentAssetsScanner.setMcpServerEnabled")(function* (
        name: string,
        enabled: boolean,
        requestedRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
      ) {
        yield* editLibraryMcpConfig(name, (entry) => ({ ...entry, disabled: !enabled }));
        return yield* scan({ projectRoots: requestedRoots ?? [] });
      }, withLibraryWritePermit);
      const updateSkill = Effect.fn("AgentAssetsScanner.updateSkill")(function* (
        slug: string,
        directory: string,
        requestedRoots?: ReadonlyArray<AgentAssetsProjectRoot>,
      ) {
        const skill = yield* findLibrarySkill(slug);
        if (skill === null) {
          return yield* new AgentAssetsError({
            detail: `No skill named ${slug} is in the app library. Refresh and try again.`,
          });
        }
        const sourceDirectory = NodePath.resolve(directory);
        if (normalizedPath(sourceDirectory) === normalizedPath(skill.directory)) {
          return yield* new AgentAssetsError({
            detail: "That is the library copy itself. Choose the updated skill folder instead.",
          });
        }
        const projects = yield* projectStore.listShells().pipe(Effect.orElseSucceed(() => []));
        const offered = yield* Effect.promise(() =>
          isOfferedSkillDirectory({
            directory: sourceDirectory,
            libraryDirectory: librarySkillsDirectory(dataDirectory),
            projectRoots: projects.map((project) => project.workspaceRoot),
            harnessDirectories: harnessSkillDirectories(homeDirectory).map((h) => h.directory),
          }),
        );
        if (!offered) {
          return yield* new AgentAssetsError({
            detail:
              "That folder was not offered by this environment. Choose a skill from a registered project or the app library.",
          });
        }
        yield* Effect.tryPromise({
          try: async () => {
            await importLibrarySkill({
              baseDirectory: dataDirectory,
              sourceDirectory,
              name: skill.name,
              force: true,
              exactName: true,
            });
            await syncSkills();
          },
          catch: (cause) =>
            new AgentAssetsError({
              detail: cause instanceof Error ? cause.message : String(cause),
            }),
        });
        return yield* scan({ projectRoots: requestedRoots ?? [] });
      }, withLibraryWritePermit);
      return { scan, installSkill, removeSkill, removeMcpServer, setMcpServerEnabled, updateSkill };
    }),
  ).pipe(Layer.orDie);
}

export const layer = makeLayer();

/** An enabled MCP server from the shared library, in the shape harness SDKs accept. */
export type LibraryMcpServerConfig =
  | {
      readonly type: "stdio";
      readonly command: string;
      readonly args: ReadonlyArray<string>;
      readonly env?: Readonly<Record<string, string>>;
    }
  | {
      readonly type: "http" | "sse";
      readonly url: string;
      readonly headers?: Readonly<Record<string, string>>;
    };

/**
 * Claude Code on native Windows spawns a stdio server without a shell, which Node refuses for the
 * 
px.cmd`/
pm.cmd` shim. Running it as `cmd.exe /c npx ...` is Claude Code's Windows form.
 */
export function windowsStdioServerConfig(
  platform: NodeJS.Platform,
  server: Extract<LibraryMcpServerConfig, { type: "stdio" }>,
): Extract<LibraryMcpServerConfig, { type: "stdio" }> {
  if (platform !== "win32" || (server.command !== "npx" && server.command !== "npm")) return server;
  return { ...server, command: "cmd.exe", args: ["/c", server.command, ...server.args] };
}

function stringRecord(value: unknown): Record<string, string> | undefined {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return undefined;
  const entries = Object.entries(value).filter(
    (entry): entry is [string, string] => typeof entry[1] === "string",
  );
  return entries.length === 0 ? undefined : Object.fromEntries(entries);
}

export interface LibraryMcpServerSelection {
  readonly servers: Record<string, LibraryMcpServerConfig>;
  /** `mcp__<server>__<tool>` names Marketplace has turned off for the session's scope. */
  readonly disallowedTools: ReadonlyArray<string>;
}

/**
 * The shared library's enabled MCP servers, keyed by name, filtered to what the Marketplace allows
 * this session: a server scoped to another project or agent is left out, and its turned-off tools
 * are named so the harness can block them. Every harness session gets these, so a server installed
 * once (Marketplace or Settings) works everywhere without per-harness setup.
 */
export async function readLibraryMcpServerSelection(
  libraryDirectory: string,
  sessionScope?: MarketplaceMcpSessionScope,
): Promise<LibraryMcpServerSelection> {
  const contents = await readFileOrNull(NodePath.join(libraryDirectory, MCP_FILE_NAME));
  if (contents === null) return { servers: {}, disallowedTools: [] };
  let parsed: unknown;
  try {
    parsed = JSON.parse(contents);
  } catch {
    return { servers: {}, disallowedTools: [] };
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { servers: {}, disallowedTools: [] };
  }
  const record = parsed as Record<string, unknown>;
  const installations = await readMarketplaceMcpInstallations(libraryDirectory);
  const servers: Record<string, LibraryMcpServerConfig> = {};
  const disallowedTools: string[] = [];
  for (const group of [record.mcpServers, record.mcp, record.servers]) {
    if (group === null || typeof group !== "object" || Array.isArray(group)) continue;
    for (const [name, raw] of Object.entries(group)) {
      if (name in servers || raw === null || typeof raw !== "object" || Array.isArray(raw))
        continue;
      const entry = raw as Record<string, unknown>;
      if (entry.disabled === true) continue;
      const installation = installations.get(name);
      if (installation !== undefined) {
        if (!marketplaceInstallationAppliesToSession(installation, sessionScope)) continue;
        for (const tool of installation.disabledTools) {
          disallowedTools.push(`mcp__${name}__${tool}`);
        }
      }
      const headers = stringRecord(entry.headers);
      const env = stringRecord(entry.env);
      const url = typeof entry.url === "string" ? entry.url.trim() : "";
      if (typeof entry.command === "string" && entry.command.trim() !== "") {
        servers[name] = windowsStdioServerConfig(HostProcess.Platform.defaultValue(), {
          type: "stdio",
          command: entry.command,
          args: Array.isArray(entry.args) ? entry.args.map(String) : [],
          ...(env === undefined ? {} : { env }),
        });
      } else if (url !== "") {
        servers[name] = {
          type: entry.type === "sse" || entry.transport === "sse" ? "sse" : "http",
          url,
          ...(headers === undefined ? {} : { headers }),
        };
      }
    }
  }
  return { servers, disallowedTools };
}

/**
 * Makes the shared library loadable as a Claude Code plugin: Claude reads `skills/` from a
 * plugin root, and the library already keeps its skills there. Returns the plugin directory, or
 * null when the library has no skills (or the manifest cannot be written).
 */
/** The library as a Claude plugin, with the skills it lists so a caller can tell when they change. */
export async function ensureLibraryClaudePlugin(libraryDirectory: string): Promise<{
  readonly directory: string;
  readonly skills: ReadonlyArray<Pick<AgentAssetSkill, "slug" | "name" | "description">>;
} | null> {
  const skills = await scanSkillDirectory(NodePath.join(libraryDirectory, "skills"));
  if (skills.length === 0) return null;
  const manifestDirectory = NodePath.join(libraryDirectory, ".claude-plugin");
  const manifestPath = NodePath.join(manifestDirectory, "plugin.json");
  const manifest = `${JSON.stringify(
    {
      name: "shared-library",
      description: "Skills shared with every harness from the app library.",
      version: "1.0.0",
    },
    null,
    2,
  )}\n`;
  try {
    if ((await readFileOrNull(manifestPath)) !== manifest) {
      await NodeFSP.mkdir(manifestDirectory, { recursive: true });
      await NodeFSP.writeFile(manifestPath, manifest, "utf8");
    }
  } catch {
    return null;
  }
  return {
    directory: libraryDirectory,
    skills: skills.map(({ slug, name, description }) => ({ slug, name, description })),
  };
}
