import * as Schema from "effect/Schema";

import { IsoDateTime, TrimmedNonEmptyString } from "./baseSchemas.ts";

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
});
export type AgentAssetMcpServer = typeof AgentAssetMcpServer.Type;

export const AgentAssetsInstallSkillInput = Schema.Struct({
  /** Folder on the environment that contains a SKILL.md. */
  directory: TrimmedNonEmptyString,
});
export type AgentAssetsInstallSkillInput = typeof AgentAssetsInstallSkillInput.Type;

export class AgentAssetsError extends Schema.TaggedError<AgentAssetsError>()("AgentAssetsError", {
  detail: Schema.String,
}) {
  override get message(): string {
    return this.detail;
  }
}

export const AgentAssetsInput = Schema.Struct({});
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
