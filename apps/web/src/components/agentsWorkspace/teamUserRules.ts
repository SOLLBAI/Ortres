import { msg } from "gt-react";

import { fnv1a32 } from "~/lib/diffRendering";
import type { SessionTurnView } from "./groupChat";
import type {
  AgentsWorkspaceState,
  TeamRule,
  TeamRuleFile,
  WorkspaceGroup,
  WorkspaceMessage,
} from "./types";

export const TEAM_RULE_LIMIT = 20;
export const TEAM_RULE_MAX_LENGTH = 300;
export const TEAM_RULE_FILE_LIMIT = 10;
/** The team document is saved whole on every change, so its files stay small. */
export const TEAM_RULE_FILE_MAX_LENGTH = 30_000;
/** Longer files start as "Read when needed": an always-sent file costs every member's context. */
const ALWAYS_SENT_DEFAULT_LENGTH = 2_000;
export const ALWAYS_SENT_MAX_LENGTH = 8_000;

type RuleFields = Pick<WorkspaceGroup, "rules" | "ruleFiles">;

/** One line, without the list marker a pasted rule may start with. */
export const cleanRuleText = (text: string) =>
  text
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^[-*] /, "");

const sameRule = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

/** The rules with one more, or null when it is empty, too long, already there or over the limit. */
export function withRule(
  rules: ReadonlyArray<TeamRule>,
  rule: TeamRule,
): ReadonlyArray<TeamRule> | null {
  const text = cleanRuleText(rule.text);
  if (
    text === "" ||
    text.length > TEAM_RULE_MAX_LENGTH ||
    rules.length >= TEAM_RULE_LIMIT ||
    rules.some((existing) => sameRule(existing.text, text))
  ) {
    return null;
  }
  return [...rules, { ...rule, text }];
}

/** What a file is about, for members that only see its name: its first heading or line. */
function ruleFileDescription(content: string): string {
  const body = content.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n/, "");
  const line =
    body
      .split("\n")
      .map((entry) => entry.replace(/^#+\s*/, "").trim())
      .find((entry) => entry !== "") ?? "";
  return line.length > 160 ? `${line.slice(0, 159).trimEnd()}…` : line;
}

export function newRuleFile(input: {
  readonly id: string;
  readonly name: string;
  readonly content: string;
}): TeamRuleFile {
  return {
    ...input,
    sending: input.content.length <= ALWAYS_SENT_DEFAULT_LENGTH ? "always" : "when-needed",
  };
}

export type RuleFileProblem = "not-markdown" | "empty" | "too-long" | "too-many" | "name-taken";

export function ruleFileProblem(
  file: { readonly name: string; readonly content: string },
  others: ReadonlyArray<TeamRuleFile>,
): RuleFileProblem | null {
  if (!/\.(?:md|markdown)$/i.test(file.name)) return "not-markdown";
  if (file.content.trim() === "") return "empty";
  if (file.content.length > TEAM_RULE_FILE_MAX_LENGTH) return "too-long";
  if (others.length >= TEAM_RULE_FILE_LIMIT) return "too-many";
  return others.some((other) => sameRule(other.name, file.name)) ? "name-taken" : null;
}

/** The user's rules as every member's session gets them; empty when the team has none. */
export function teamUserRulesText(group: RuleFields): string {
  const rules = group.rules ?? [];
  const files = group.ruleFiles ?? [];
  const always = files.filter((file) => file.sending === "always");
  const whenNeeded = files.filter((file) => file.sending === "when-needed");
  return [
    rules.length === 0 ? "" : rules.map((rule, index) => `${index + 1}. ${rule.text}`).join("\n"),
    ...always.map((file) => `Rule file ${file.name}:\n${file.content.trim()}`),
    whenNeeded.length === 0
      ? ""
      : [
          "Rule files to read with team_rule_read before work they cover:",
          ...whenNeeded.map((file) => `- ${file.name}: ${ruleFileDescription(file.content)}`),
        ].join("\n"),
  ]
    .filter((part) => part !== "")
    .join("\n\n");
}

/** Stands in for the rules in a session's saved snapshot, which would otherwise copy every file. */
export const teamUserRulesKey = (text: string): string =>
  text === "" ? "" : `${text.length}:${fnv1a32(text)}`;

// Harnesses name MCP tools differently: "t3-code.team_rule_add", "mcp__t3-code__team_rule_add",
// and Kilo's "t3-code_team_rule_add".
export const RULE_ADD_TOOL = /(?:^|\.|__|t3-code_)team_rule_add$/i;

/** The rules a run added with team_rule_add calls the server accepted, in order. */
export function runRules(view: SessionTurnView, runId: string): ReadonlyArray<string> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<string> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    if (!RULE_ADD_TOOL.test(item.toolName ?? "")) return [];
    const { rule } = (item.input ?? {}) as { readonly rule?: unknown };
    return typeof rule === "string" && cleanRuleText(rule) !== "" ? [cleanRuleText(rule)] : [];
  });
}

/** Adds the rules a member was asked to remember, each with a card in the chat to undo it. */
export function addRulesFromChat(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly agentId: string;
    readonly rules: ReadonlyArray<string>;
    readonly at: string;
    readonly newId: () => string;
  },
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === input.groupId);
  const agent = state.agents.find((candidate) => candidate.id === input.agentId);
  if (group === undefined || agent === undefined || group.rulesFromChat === false) return state;
  let rules = group.rules ?? [];
  const cards: Array<WorkspaceMessage> = [];
  for (const text of input.rules) {
    const id = input.newId();
    const next = withRule(rules, { id, text, addedBy: agent.name });
    if (next === null) continue;
    rules = next;
    cards.push({
      id: input.newId(),
      role: "system",
      text: msg("@{name} added a rule: {rule}", { name: agent.name, rule: text }),
      at: input.at,
      visibility: "group",
      ruleId: id,
    });
  }
  if (cards.length === 0) return state;
  return {
    ...state,
    groups: state.groups.map((candidate) =>
      candidate.id === input.groupId ? { ...candidate, rules } : candidate,
    ),
    messages: {
      ...state.messages,
      [input.groupId]: [...(state.messages[input.groupId] ?? []), ...cards],
    },
  };
}
