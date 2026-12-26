import { describe, expect, it } from "vite-plus/test";

import { sessionTurnOutcome } from "./groupChat";
import { shortToolName, teamToolPattern } from "./teamToolName";

const PREFIXES = [
  "",
  "t3-code.",
  "mcp__t3-code__",
  "t3-code_",
  "t3-code-0025fe0b3251fd52_",
  "t3-code-a06bd23b-26dd-444a-b07c-c22ff4f7bd1e_",
];

describe("team tool names", () => {
  // regression: Kilo's shared server names tools after the thread, so every team call was ignored:
  // the manager was told its tasks went out, and no member got one
  it.each(PREFIXES)("applies every team call of a tool named with %j", (prefix) => {
    const call = (tool: string, input: unknown) => ({
      runId: "run-1",
      type: "dynamic_tool",
      status: "completed",
      toolName: `${prefix}${tool}`,
      input,
    });
    const outcome = sessionTurnOutcome(
      {
        runs: [{ id: "run-1", status: "completed", userMessageId: "message-1" }],
        messages: [{ runId: "run-1", role: "assistant", text: "Done.", streaming: false }],
        turnItems: [
          call("team_queue_add", { tasks: [{ key: "a", task: "Fix the login" }] }),
          call("team_queue_send", { tasks: [{ key: "a", to: "Kilo Code 3" }] }),
          call("team_send", { message: "@Kilo Code 4: Fix the logout" }),
          call("team_cancel", { members: ["Kilo Code 5"], reason: "Stuck" }),
          call("team_task_return", { cards: [2], reason: "Stuck" }),
          call("team_rule_add", { rule: "Name branches fix/<issue>" }),
          call("team_rule_update", { rule: "Old", newRule: "New" }),
          call("team_rule_remove", { rules: ["Stale"] }),
        ],
      },
      "message-1",
    );
    expect(outcome).toMatchObject({
      kind: "answered",
      queueOps: [
        { kind: "add", key: "a", task: "Fix the login" },
        { kind: "send", key: "a", to: "Kilo Code 3" },
      ],
      sends: [{ message: "@Kilo Code 4: Fix the logout" }],
      cancels: [{ members: ["Kilo Code 5"], reason: "Stuck" }],
      returns: [{ cards: [2], reason: "Stuck" }],
      rules: [
        { kind: "add", rule: "Name branches fix/<issue>" },
        { kind: "update", rule: "Old", newRule: "New" },
        { kind: "remove", rule: "Stale" },
      ],
    });
    expect(shortToolName(`${prefix}t3_team_context`)).toBe("t3_team_context");
  });

  it("leaves other tools with a similar ending alone", () => {
    expect(teamToolPattern("team_send").test("myteam_send")).toBe(false);
    expect(teamToolPattern("team_send").test("other_team_send")).toBe(false);
  });
});
