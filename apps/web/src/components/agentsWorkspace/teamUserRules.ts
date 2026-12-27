import { msg } from "gt-react";

import { fnv1a32 } from "~/lib/diffRendering";
import type { SessionTurnView } from "./groupChat";
import { teamToolPattern } from "./teamToolName";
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

export const RULE_CHANGE_TOOL = teamToolPattern("team_rule_(add|update|remove)");

/** A change to the team's rules a member was asked for; `rule` is a rule's text as it stands. */
export type TeamRuleChange =
  | { readonly kind: "add"; readonly rule: string }
  | { readonly kind: "update"; readonly rule: string; readonly newRule: string }
  | { readonly kind: "remove"; readonly rule: string };

const cleaned = (value: unknown): string => (typeof value === "string" ? cleanRuleText(value) : "");

/** The rule changes of a run: its team_rule_* calls the server accepted, in order. */
export function runRules(view: SessionTurnView, runId: string): ReadonlyArray<TeamRuleChange> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<TeamRuleChange> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    const kind = RULE_CHANGE_TOOL.exec(item.toolName ?? "")?.[1];
    if (kind === undefined) return [];
    const input = (item.input ?? {}) as {
      readonly rule?: unknown;
      readonly newRule?: unknown;
      readonly rules?: unknown;
    };
    if (kind === "remove") {
      return (Array.isArray(input.rules) ? input.rules : []).flatMap((entry) => {
        const rule = cleaned(entry);
        return rule === "" ? [] : [{ kind, rule }];
      });
    }
    const rule = cleaned(input.rule);
    if (rule === "") return [];
    if (kind === "add") return [{ kind, rule }];
    const newRule = cleaned(input.newRule);
    return newRule === "" ? [] : [{ kind: "update", rule, newRule }];
  });
}

/** A rule put back as it was, whether it was changed or removed since. */
export function restoreRule(
  rules: ReadonlyArray<TeamRule>,
  rule: TeamRule,
): ReadonlyArray<TeamRule> {
  return rules.some((existing) => existing.id === rule.id)
    ? rules.map((existing) =>
        existing.id === rule.id ? { ...existing, text: rule.text } : existing,
      )
    : (withRule(rules, rule) ?? rules);
}

/** Applies the rule changes a member was asked for, each with a card in the chat to undo it. */
export function applyRuleChanges(
  state: AgentsWorkspaceState,
  input: {
    readonly groupId: string;
    readonly agentId: string;
    readonly changes: ReadonlyArray<TeamRuleChange>;
    readonly at: string;
    readonly newId: () => string;
  },
): AgentsWorkspaceState {
  const group = state.groups.find((candidate) => candidate.id === input.groupId);
  const agent = state.agents.find((candidate) => candidate.id === input.agentId);
  if (group === undefined || agent === undefined || group.rulesFromChat === false) return state;
  const name = agent.name;
  let rules = group.rules ?? [];
  const cards: Array<WorkspaceMessage> = [];
  const post = (text: string, rule: Pick<WorkspaceMessage, "ruleId" | "ruleWas">) =>
    cards.push({
      id: input.newId(),
      role: "system",
      text,
      at: input.at,
      visibility: "group",
      ...rule,
    });
  for (const change of input.changes) {
    if (change.kind === "add") {
      const id = input.newId();
      const next = withRule(rules, { id, text: change.rule, addedBy: name });
      if (next === null) continue;
      rules = next;
      post(msg("@{name} added a rule: {rule}", { name, rule: change.rule }), { ruleId: id });
      continue;
    }
    const existing = rules.find((rule) => sameRule(rule.text, change.rule));
    if (existing === undefined) continue;
    const others = rules.filter((rule) => rule.id !== existing.id);
    if (change.kind === "remove") {
      rules = others;
      post(msg("@{name} removed a rule: {rule}", { name, rule: existing.text }), {
        ruleId: existing.id,
        ruleWas: existing.text,
      });
      continue;
    }
    if (
      change.newRule === existing.text ||
      change.newRule.length > TEAM_RULE_MAX_LENGTH ||
      others.some((rule) => sameRule(rule.text, change.newRule))
    ) {
      continue;
    }
    rules = rules.map((rule) =>
      rule.id === existing.id ? { ...rule, text: change.newRule } : rule,
    );
    post(
      msg("@{name} changed a rule: {rule} (it was: {before})", {
        name,
        rule: change.newRule,
        before: existing.text,
      }),
      { ruleId: existing.id, ruleWas: existing.text },
    );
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
