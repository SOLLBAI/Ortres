import * as Schema from "effect/Schema";

import { IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";

export const AgentAssetOrigin = Schema.Literals(["library", "project", "harness"]);
export type AgentAssetOrigin = typeof AgentAssetOrigin.Type;

/** A skill folder found on disk: the global library or a harness skills directory. */
export const AgentAssetSkill = Schema.Struct({
  /** Frontmatter name when present, otherwise the folder name. */
  name: TrimmedNonEmptyString,
  /** Folder name, which is the link name used by harnesses. */
  slug: TrimmedNonEmptyString,
  description: Schema.NullOr(TrimmedNonEmptyString),
  /** Where the SKILL.md lives, so the UI can open it. */
  directory: TrimmedNonEmptyString,
  /** Harness or library that owns the folder, for example `Claude Code`. */
  source: TrimmedNonEmptyString,
  /** `library` assets are shared from the app library; `project` ones live in one project folder;
   * `harness` ones were configured directly in one coding harness. */
  origin: Schema.optionalKey(AgentAssetOrigin),
});
export type AgentAssetSkill = typeof AgentAssetSkill.Type;

/** An MCP server declared in a library file or a harness configuration file. */
export const AgentAssetMcpServer = Schema.Struct({
  name: TrimmedNonEmptyString,
  source: TrimmedNonEmptyString,
  /** The configuration file that declares it. */
  path: TrimmedNonEmptyString,
  transport: Schema.NullOr(TrimmedNonEmptyString),
  command: Schema.NullOr(TrimmedNonEmptyString),
  url: Schema.NullOr(TrimmedNonEmptyString),
  disabled: Schema.Boolean,
  origin: Schema.optionalKey(AgentAssetOrigin),
});
export type AgentAssetMcpServer = typeof AgentAssetMcpServer.Type;

/** A project folder whose own `.claude/skills` and `.mcp.json` should be listed too. */
export const AgentAssetsProjectRoot = Schema.Struct({
  path: TrimmedNonEmptyString,
  title: TrimmedNonEmptyString,
});
export type AgentAssetsProjectRoot = typeof AgentAssetsProjectRoot.Type;

export const AgentAssetsInstallSkillInput = Schema.Struct({
  /** Folder on the environment that contains a SKILL.md. */
  directory: TrimmedNonEmptyString,
  /** Project roots to include in the list returned after the import. */
  projectRoots: Schema.optionalKey(Schema.Array(AgentAssetsProjectRoot)),
});
export type AgentAssetsInstallSkillInput = typeof AgentAssetsInstallSkillInput.Type;

export const AgentAssetsRemoveSkillInput = Schema.Struct({
  /** Library folder name, as reported by the scanner's `slug`. */
  slug: TrimmedNonEmptyString,
  /** Project roots to include in the list returned after the change. */
  projectRoots: Schema.optionalKey(Schema.Array(AgentAssetsProjectRoot)),
});
export type AgentAssetsRemoveSkillInput = typeof AgentAssetsRemoveSkillInput.Type;

export const AgentAssetsRemoveMcpServerInput = Schema.Struct({
  /** Library MCP server name, as reported by the scanner. */
  name: TrimmedNonEmptyString,
  /** Project roots to include in the list returned after the change. */
  projectRoots: Schema.optionalKey(Schema.Array(AgentAssetsProjectRoot)),
});
export type AgentAssetsRemoveMcpServerInput = typeof AgentAssetsRemoveMcpServerInput.Type;

export const AgentAssetsSetMcpServerEnabledInput = Schema.Struct({
  /** Library MCP server name, as reported by the scanner. */
  name: TrimmedNonEmptyString,
  enabled: Schema.Boolean,
  /** Project roots to include in the list returned after the change. */
  projectRoots: Schema.optionalKey(Schema.Array(AgentAssetsProjectRoot)),
});
export type AgentAssetsSetMcpServerEnabledInput = typeof AgentAssetsSetMcpServerEnabledInput.Type;

export const AgentAssetsUpdateSkillInput = Schema.Struct({
  /** Library folder name, as reported by the scanner's `slug`. */
  slug: TrimmedNonEmptyString,
  /** Folder on the environment that holds the replacement SKILL.md. */
  directory: TrimmedNonEmptyString,
  /** Project roots to include in the list returned after the change. */
  projectRoots: Schema.optionalKey(Schema.Array(AgentAssetsProjectRoot)),
});
export type AgentAssetsUpdateSkillInput = typeof AgentAssetsUpdateSkillInput.Type;

export class AgentAssetsError extends Schema.TaggedError<AgentAssetsError>()("AgentAssetsError", {
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}

export const AgentAssetsInput = Schema.Struct({
  projectRoots: Schema.optionalKey(Schema.Array(AgentAssetsProjectRoot)),
});
export type AgentAssetsInput = typeof AgentAssetsInput.Type;

export const AgentAssetsResult = Schema.Struct({
  skills: Schema.Array(AgentAssetSkill),
  mcpServers: Schema.Array(AgentAssetMcpServer),
  /** The app library these assets come from, so empty states can show it. */
  libraryPath: TrimmedNonEmptyString,
  scannedAt: IsoDateTime,
  /** Directories and files the scan looked at, so the UI can say what was searched. */
  scannedPaths: Schema.Array(TrimmedNonEmptyString),
});
export type AgentAssetsResult = typeof AgentAssetsResult.Type;
