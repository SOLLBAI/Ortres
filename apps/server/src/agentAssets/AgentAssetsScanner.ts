// @effect-diagnostics nodeBuiltinImport:off -- Read-only disk scan of the app's own library.
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import {
  AgentAssetsError,
  type AgentAssetMcpServer,
  type AgentAssetSkill,
  type AgentAssetsResult,
} from "@t3tools/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import { importLibrarySkill, librarySkillsDirectory } from "./SkillLibrary.ts";

const SKILL_FILE_NAME = "SKILL.md";
const MAX_NAME_LENGTH = 200;
const FRONTMATTER_PATTERN = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/;
const LIBRARY_SOURCE = "M3 Code library";
const MCP_FILE_NAME = "mcp.json";

export interface AgentAssetsScanInput {
  readonly homeDirectory: string;
  /** Defaults to T3CODE_HOME or the `.t3` folder in the home directory. */
  readonly dataDirectory?: string;
  /** ISO timestamp for the result; the caller owns the clock. */
  readonly now: string;
}

function bounded(value: string): string {
  return value.trim().slice(0, MAX_NAME_LENGTH);
}

function dataDirectoryOf(
  input: Pick<AgentAssetsScanInput, "homeDirectory" | "dataDirectory">,
): string {
  return (
    input.dataDirectory ??
    process.env.T3CODE_HOME?.trim() ??
    NodePath.join(input.homeDirectory, ".t3")
  );
}

async function readFileOrNull(path: string): Promise<string | null> {
  try {
    return await NodeFSP.readFile(path, "utf8");
  } catch {
    return null;
  }
}

async function exists(path: string): Promise<boolean> {
  try {
    await NodeFSP.access(path);
    return true;
  } catch {
    return false;
  }
}

function parseFrontmatter(contents: string): { name?: string; description?: string } {
  const match = FRONTMATTER_PATTERN.exec(contents);
  if (!match) return {};
  const fields: { name?: string; description?: string } = {};
  for (const line of (match[1] ?? "").split(/\r?\n/)) {
    const separator = line.indexOf(":");
    if (separator <= 0) continue;
    const key = line.slice(0, separator).trim();
    if (key !== "name" && key !== "description") continue;
    const raw = line
      .slice(separator + 1)
      .replace(/\s+#.*$/, "")
      .trim();
    if (raw === "") continue;
    fields[key] =
      (raw.startsWith('"') && raw.endsWith('"')) || (raw.startsWith("'") && raw.endsWith("'"))
        ? raw.slice(1, -1)
        : raw;
  }
  return fields;
}

async function scanSkillDirectory(root: string): Promise<ReadonlyArray<AgentAssetSkill>> {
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
    const frontmatter = parseFrontmatter(contents);
    skills.push({
      name: bounded(frontmatter.name ?? entry.name) || entry.name,
      slug: bounded(entry.name) || entry.name,
      description: frontmatter.description?.trim() ? bounded(frontmatter.description) : null,
      directory,
      source: LIBRARY_SOURCE,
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

export async function scanAgentAssets(input: AgentAssetsScanInput): Promise<AgentAssetsResult> {
  const skillsDirectory = librarySkillsDirectory(dataDirectoryOf(input));
  const scannedPaths: string[] = [];
  const skills = await scanSkillDirectory(skillsDirectory);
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

  return {
    skills,
    mcpServers,
    libraryPath: NodePath.join(dataDirectoryOf(input), "library"),
    scannedAt: input.now,
    scannedPaths,
  };
}

export class AgentAssetsScanner extends Context.Service<
  AgentAssetsScanner,
  {
    readonly scan: Effect.Effect<AgentAssetsResult>;
    readonly installSkill: (
      directory: string,
    ) => Effect.Effect<AgentAssetsResult, AgentAssetsError>;
  }
>()("t3/agentAssets/AgentAssetsScanner") {}

export const layer = Layer.effect(
  AgentAssetsScanner,
  Effect.gen(function* () {
    const homeDirectory = NodeOS.homedir();
    const scan = Effect.gen(function* () {
      const now = DateTime.formatIso(yield* DateTime.now);
      return yield* Effect.promise(() => scanAgentAssets({ homeDirectory, now }));
    });
    const installSkill = Effect.fn("AgentAssetsScanner.installSkill")(function* (
      directory: string,
    ) {
      yield* Effect.tryPromise({
        try: async () => {
          const dataDirectory = dataDirectoryOf({ homeDirectory });
          await importLibrarySkill({ baseDirectory: dataDirectory, sourceDirectory: directory });
        },
        catch: (cause) =>
          new AgentAssetsError({
            detail: cause instanceof Error ? cause.message : String(cause),
          }),
      });
      return yield* scan;
    });
    return { scan, installSkill };
  }),
).pipe(Layer.orDie);
