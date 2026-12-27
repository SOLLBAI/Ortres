import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { GroupSessionWatchers } from "./GroupSessionWatchers";
import type { WorkspaceGroupRequest } from "./types";

const mock = vi.hoisted(() => ({ details: null as unknown }));

vi.mock("~/state/entities", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/state/entities")>()),
  useThreadRunDetails: () => mock.details,
}));

/** A session where every listed turn's run failed out of capacity. */
function failedTurns(turnMessageIds: ReadonlyArray<string>) {
  return {
    thread: { worktreePath: null, branch: null },
    runs: turnMessageIds.map((id, index) => ({
      id: `run-${index}`,
      userMessageId: id,
      status: "failed",
    })),
    messages: [],
    turnItems: turnMessageIds.map((_, index) => ({
      id: `error-${index}`,
      ordinal: index,
      runId: `run-${index}`,
      type: "error",
      status: "failed",
      failure: {
        class: "provider_error",
        message: "Internal error: Service temporarily unavailable. Please try again later.",
        code: "-32603",
      },
    })),
  };
}

function request(turnMessageId: string): WorkspaceGroupRequest {
  return {
    id: "request-1",
    groupId: "team",
    agentId: "member",
    messageId: "request-1",
    status: "running",
    createdAt: "2026-01-01T10:00:00.000Z",
    threadId: "thread-1",
    turnMessageId,
    depth: 1,
  } as unknown as WorkspaceGroupRequest;
}

it("settles a continued request again when its next run stops too", async () => {
  const onSettle = vi.fn();
  const props = {
    environmentId: "env",
    agentNames: new Map([["member", "Member"]]),
    onSettle,
    onClaim: async () => true,
    onStartQueued: vi.fn(),
    onCancelQueued: vi.fn(),
  };

  mock.details = failedTurns(["turn-1"]);
  const screen = await render(<GroupSessionWatchers {...props} requests={[request("turn-1")]} />);
  await vi.waitFor(() => expect(onSettle).toHaveBeenCalledTimes(1));
  expect(onSettle.mock.calls[0]?.[1]).toMatchObject({ succeeded: false, turnMessageId: "turn-1" });

  // The team told it to continue: same request, new turn, and that run fails as well.
  mock.details = failedTurns(["turn-1", "turn-2"]);
  await screen.rerender(<GroupSessionWatchers {...props} requests={[request("turn-2")]} />);
  await vi.waitFor(() => expect(onSettle).toHaveBeenCalledTimes(2));
  expect(onSettle.mock.calls[1]?.[1]).toMatchObject({ succeeded: false, turnMessageId: "turn-2" });
});

/** A finished run with no last message, after these team tool calls. */
function endedAfter(calls: ReadonlyArray<readonly [string, object]>) {
  return {
    thread: { worktreePath: null, branch: null },
    runs: [{ id: "run-1", userMessageId: "turn-1", status: "completed" }],
    messages: [],
    turnItems: calls.map(([toolName, input], index) => ({
      id: `call-${index}`,
      ordinal: index,
      runId: "run-1",
      type: "dynamic_tool",
      toolName: `mcp__t3-code__${toolName}`,
      status: "completed",
      input,
    })),
  };
}

it.each([
  ["did nothing", [], { noReport: true, unanswered: true, silent: false }],
  [
    "sent team messages",
    [["team_send", { message: "Login fixed on fix/login." }]],
    { noReport: undefined, unanswered: undefined, silent: true },
  ],
  [
    "only said where the task stands",
    [["team_task_status", { status: "blocked", note: "No access" }]],
    { noReport: undefined, unanswered: true },
  ],
  [
    "only changed a rule",
    [["team_rule_add", { rule: "Run the tests" }]],
    { noReport: undefined, unanswered: true },
  ],
] as const)("reports a member without a last message that %s", async (_name, calls, expected) => {
  const onSettle = vi.fn();
  mock.details = endedAfter(calls);
  await using _screen = await render(
    <GroupSessionWatchers
      environmentId="env"
      agentNames={new Map([["member", "Member"]])}
      onSettle={onSettle}
      onClaim={async () => true}
      onStartQueued={vi.fn()}
      onCancelQueued={vi.fn()}
      requests={[{ ...request("turn-1"), handoffTaskId: "task" }]}
    />,
  );
  await vi.waitFor(() => expect(onSettle).toHaveBeenCalledTimes(1));
  const outcome = onSettle.mock.calls[0]![1] as Record<string, unknown>;
  expect(outcome).toMatchObject({ succeeded: true });
  expect(Object.fromEntries(Object.keys(expected).map((key) => [key, outcome[key]]))).toEqual(
    expected,
  );
});
