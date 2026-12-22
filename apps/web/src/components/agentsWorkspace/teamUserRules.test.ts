import { describe, expect, it } from "vite-plus/test";

import { sessionTurnText } from "./groupChat";
import { plansPolicy } from "./managerPackage";
import {
  addRulesFromChat,
  newRuleFile,
  ruleFileProblem,
  runRules,
  TEAM_RULE_LIMIT,
  withRule,
} from "./teamUserRules";
import type { AgentsWorkspaceState, WorkspaceGroup } from "./types";
import { createAgent } from "./workspaceData";

const member = { ...createAgent({ name: "Mia", groupId: "team-1" }), id: "mia" };
const team = (patch: Partial<WorkspaceGroup> = {}): WorkspaceGroup => ({
  id: "team-1",
  name: "Team",
  color: "#5b8cff",
  collapsed: false,
  deputyId: "mia",
  leaderId: "mia",
  ownerIsUser: true,
  ...patch,
});
const turn = (group: WorkspaceGroup, previousRosterKey?: string, reintroduce = false) =>
  sessionTurnText({
    agent: member,
    group,
    members: [member],
    edges: [],
    text: "Go on",
    firstTurn: previousRosterKey === undefined,
    previousRosterKey,
    reintroduce,
  });

describe("rules in a member's session", () => {
  const rules = [{ id: "r1", text: "Reply in Vietnamese" }];

  it("sends them once, again when they change, and again after a compaction", () => {
    const first = turn(team({ rules }));
    expect(first.text).toContain("1. Reply in Vietnamese");
    expect(turn(team({ rules }), first.rosterKey).text).not.toContain("Reply in Vietnamese");
    expect(turn(team({ rules }), first.rosterKey, true).text).toContain("1. Reply in Vietnamese");

    const changed = turn(
      team({ rules: [{ id: "r1", text: "Reply in English" }] }),
      first.rosterKey,
    );
    expect(changed.text).toContain("1. Reply in English");
    expect(turn(team(), changed.rosterKey).text).toContain("(none)");
  });

  it("tells a session from before rules existed nothing when the team has none", () => {
    const { rules: _rules, ...old } = JSON.parse(turn(team()).rosterKey) as Record<string, unknown>;
    expect(turn(team(), JSON.stringify(old)).text).not.toContain("Rules the user set");
  });

  it("sends short files in full, names long ones, and keeps files out of the saved key", () => {
    const short = newRuleFile({ id: "f1", name: "style.md", content: "# Style\nUse tabs." });
    const long = newRuleFile({
      id: "f2",
      name: "release.md",
      content: `# How to release\n${"step ".repeat(800)}`,
    });
    const sent = turn(team({ ruleFiles: [short, long] }));
    expect(sent.text).toContain("Use tabs.");
    expect(sent.text).toContain("- release.md: How to release");
    expect(sent.text).not.toContain("step step");
    expect(sent.rosterKey).not.toContain("Use tabs.");
  });
});

describe("adding rules", () => {
  it("cleans a rule and refuses empty, repeated and too many ones", () => {
    const one = withRule([], { id: "a", text: " - Run  the tests " });
    expect(one).toEqual([{ id: "a", text: "Run the tests" }]);
    expect(withRule(one!, { id: "b", text: "run the tests" })).toBeNull();
    expect(withRule([], { id: "b", text: "  " })).toBeNull();
    const full = Array.from({ length: TEAM_RULE_LIMIT }, (_, index) => ({
      id: `${index}`,
      text: `Rule ${index}`,
    }));
    expect(withRule(full, { id: "x", text: "One more" })).toBeNull();
  });

  it("takes only Markdown files with a free name", () => {
    const style = newRuleFile({ id: "f1", name: "style.md", content: "x" });
    expect(ruleFileProblem({ name: "a.txt", content: "x" }, [])).toBe("not-markdown");
    expect(ruleFileProblem({ name: "Style.md", content: "x" }, [style])).toBe("name-taken");
    expect(ruleFileProblem({ name: "new.md", content: "x" }, [style])).toBeNull();
  });

  const state = (group: WorkspaceGroup): AgentsWorkspaceState =>
    ({
      agents: [member],
      groups: [group],
      edges: [],
      tasks: [],
      events: [],
      messages: {},
      updatedAt: "2026-12-22T00:00:00.000Z",
    }) as unknown as AgentsWorkspaceState;
  const add = (group: WorkspaceGroup, rules: ReadonlyArray<string>) => {
    let id = 0;
    return addRulesFromChat(state(group), {
      groupId: "team-1",
      agentId: "mia",
      rules,
      at: "2026-12-22T00:00:00.000Z",
      newId: () => `id-${(id += 1)}`,
    });
  };

  it("adds a rule from the chat with a card that points at it", () => {
    const next = add(team(), ["Run the tests", "run the tests"]);
    const rules = next.groups[0]!.rules!;
    expect(rules).toEqual([expect.objectContaining({ text: "Run the tests", addedBy: "Mia" })]);
    expect(next.messages["team-1"]).toEqual([expect.objectContaining({ ruleId: rules[0]!.id })]);
  });

  it("adds nothing when the user turned it off", () => {
    const off = team({ rulesFromChat: false });
    expect(add(off, ["Run the tests"]).groups[0]).toBe(off);
  });

  it("reads accepted tool calls only", () => {
    const item = (status: string, rule: string) => ({
      runId: "run",
      type: "dynamic_tool",
      toolName: "mcp__t3-code__team_rule_add",
      status,
      input: { rule },
    });
    const view = { turnItems: [item("completed", "Keep"), item("failed", "Drop")] };
    expect(runRules(view as never, "run")).toEqual(["Keep"]);
  });
});

it("shows a team saved with approval on as Ask me first", () => {
  expect(plansPolicy({ decidePolicy: "decide", requireApproval: true })).toBe("ask");
  expect(plansPolicy({ decidePolicy: "decide" })).toBe("decide");
});
