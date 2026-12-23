/**
 * Matches a team tool in a session's tool calls; `tool` is a regular expression source. Harnesses
 * name MCP tools differently: "t3-code.team_send", "mcp__t3-code__team_send", "t3-code_team_send",
 * and on a server several sessions share (Kilo, OpenCode) "t3-code-<thread>_team_send".
 */
export const teamToolPattern = (tool: string): RegExp =>
  new RegExp(String.raw`(?:^|\.|__|t3-code(?:-[\w-]+)?_)${tool}$`, "i");

/** A tool's name without the MCP server in front, for a session's step label. */
export const shortToolName = (name: string): string =>
  name.replace(/^.*(?:\.|__|t3-code(?:-[^_]+)?_)/, "");
