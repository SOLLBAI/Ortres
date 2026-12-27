import { expect, it } from "vite-plus/test";

import { sessionTurnOutcome } from "./groupChat";
import { keepStoppedTurnChanges } from "./stoppedTurnChanges";
import type { AgentsWorkspaceState } from "./types";

const AT = "2026-01-01T10:00:00.000Z";

const state = {
  agents: [
    { id: "lead", name: "Lead", groupId: "team" },
    { id: "dev", name: "Dev", groupId: "team" },
  ],
  groups: [{ id: "team", deputyId: "lead", rules: [{ id: "r", text: "Old rule" }] }],
  tasks: [
    {
      id: "t",
      agentId: "dev",
      title: "Fix login",
      status: "completed",
      assignedBy: "lead",
      card: 1,
      startedAt: AT,
      finishedAt: AT,
      progress: 100,
      result: "Done",
    },
  ],
  messages: {},
} as unknown as AgentsWorkspaceState;

const stoppedRun = () => {
  const tool = (toolName: string, input: object) => ({
    runId: "run",
    type: "dynamic_tool",
    toolName: `mcp__t3-code__${toolName}`,
    status: "completed",
    input,
  });
  const outcome = sessionTurnOutcome(
    {
      runs: [{ id: "run", userMessageId: "turn", status: "interrupted", startedAt: AT }],
      messages: [],
      turnItems: [
        tool("team_queue_remove", { keys: ["card #1"] }),
        tool("team_queue_add", { tasks: [{ key: "new", task: "More work" }] }),
        tool("team_rule_remove", { rules: ["Old rule"] }),
      ],
    } as never,
    "turn",
  );
  if (outcome.kind !== "failed") throw new Error(outcome.kind);
  return outcome;
};

it("keeps the removals of a stopped manager turn and starts none of its new work", () => {
  let id = 0;
  const { removals = [], rules = [] } = stoppedRun();
  const next = keepStoppedTurnChanges(state, {
    request: { groupId: "team", agentId: "lead" },
    removals,
    rules,
    at: AT,
    newId: () => `id-${(id += 1)}`,
  });
  expect(next.tasks).toEqual([]);
  expect(next.groups[0]?.rules).toEqual([]);
});

it("leaves the board alone when the stopped member is not the manager", () => {
  const { removals = [] } = stoppedRun();
  const next = keepStoppedTurnChanges(state, {
    request: { groupId: "team", agentId: "dev" },
    removals,
    rules: [],
    at: AT,
    newId: () => "id",
  });
  expect(next.tasks).toBe(state.tasks);
});
