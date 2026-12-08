import { describe, expect, it } from "vite-plus/test";

import { startGroupRequest } from "./groupChat";
import {
  DEFAULT_REPLY_DELAY_SECONDS,
  groupBatchDeadline,
  pendingBatches,
  queueBatchedMessage,
  replyDelaySeconds,
  rescheduleWaits,
  unsendWaitingMessage,
} from "./replyBatching";
import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

const AT = "2026-01-01T10:00:00.000Z";
const AT2 = "2026-01-01T10:00:20.000Z";

const team: WorkspaceGroup = { id: "team", name: "Team", color: "#5b8cff", collapsed: false };

function state(): AgentsWorkspaceState {
  return {
    version: 1,
    projectId: "project",
    agents: [
      {
        id: "deputy",
        name: "Deputy",
        groupId: "team",
        status: "idle",
        progress: 0,
        currentTask: "No active task",
        parentId: null,
      } as unknown as WorkspaceAgent,
    ],
    groups: [team],
    edges: [],
    tasks: [],
    messages: { team: [] },
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: AT,
  };
}

function queuedTwice(): AgentsWorkspaceState {
  const once = queueBatchedMessage(state(), {
    groupId: "team",
    agentId: "deputy",
    text: "make a landing page",
    id: "m1",
    at: AT,
  });
  return queueBatchedMessage(once, {
    groupId: "team",
    agentId: "deputy",
    text: " dark theme please ",
    id: "m2",
    at: AT2,
  });
}

describe("replyDelaySeconds", () => {
  it("waits a minute unless the team chose otherwise", () => {
    expect(replyDelaySeconds(team)).toBe(DEFAULT_REPLY_DELAY_SECONDS);
    expect(replyDelaySeconds({ replyDelaySeconds: 0 })).toBe(0);
    expect(replyDelaySeconds({ replyDelaySeconds: 15 })).toBe(15);
    expect(replyDelaySeconds({ replyDelaySeconds: -1 })).toBe(DEFAULT_REPLY_DELAY_SECONDS);
  });
});

describe("pendingBatches", () => {
  it("gathers an agent's waiting messages into one text, timed from the last", () => {
    const queued = queuedTwice();
    expect(queued.messages.team).toHaveLength(2);
    expect(pendingBatches(queued)).toEqual([
      {
        groupId: "team",
        agentId: "deputy",
        messageIds: ["m1", "m2"],
        text: "make a landing page\n\ndark theme please",
        lastAt: AT2,
      },
    ]);
    expect(groupBatchDeadline(queued, team)).toBe(
      Date.parse(AT2) + DEFAULT_REPLY_DELAY_SECONDS * 1000,
    );
    expect(groupBatchDeadline(state(), team)).toBeNull();
  });

  it("sends the batch as one request made of the messages already in the chat", () => {
    const queued = queuedTwice();
    const batch = pendingBatches(queued)[0]!;
    const sent = startGroupRequest(queued, {
      groupId: "team",
      agentId: "deputy",
      text: batch.text,
      requestId: "m2",
      at: AT2,
      batchedMessageIds: batch.messageIds,
    });
    const log = sent.messages.team ?? [];

    // No extra message: the two waiting ones become the request.
    expect(log.map((message) => message.id)).toEqual(["m1", "m2"]);
    expect(log.every((message) => message.pending === undefined)).toBe(true);
    expect(log.every((message) => message.requestId === "m2")).toBe(true);
    expect(pendingBatches(sent)).toEqual([]);
    expect(sent.groupRequests).toEqual([
      expect.objectContaining({ id: "m2", messageId: "m2", text: batch.text, agentId: "deputy" }),
    ]);
  });
});

describe("rescheduleWaits", () => {
  it("re-times each waiting batch from its own deadline when the delay changes", () => {
    const queued = queuedTwice();
    const now = Date.parse(AT2) + 5_000;

    expect(rescheduleWaits(queued, "team", 15, now)).toEqual([
      { groupId: "team", agentId: "deputy", delayMs: 10_000 },
    ]);
    expect(rescheduleWaits(queued, "team", 60, now)).toEqual([
      { groupId: "team", agentId: "deputy", delayMs: 55_000 },
    ]);
  });

  it("makes an overdue batch ready to send now when the delay drops, including right away", () => {
    const now = Date.parse(AT2) + 5_000;
    expect(rescheduleWaits(queuedTwice(), "team", 2, now)).toEqual([
      { groupId: "team", agentId: "deputy", delayMs: -3_000 },
    ]);
    expect(rescheduleWaits(queuedTwice(), "team", 0, now)[0]?.delayMs).toBeLessThanOrEqual(0);
  });

  it("leaves other teams' waiting messages alone", () => {
    expect(rescheduleWaits(state(), "team", 15, Date.parse(AT2))).toEqual([]);
    expect(rescheduleWaits(queuedTwice(), "other", 15, Date.parse(AT2))).toEqual([]);
  });
});

describe("unsendWaitingMessage", () => {
  it("takes back a waiting message, so the rest go out without it", () => {
    const after = unsendWaitingMessage(queuedTwice(), { groupId: "team", messageId: "m2" });
    expect(after.messages.team?.map((message) => message.id)).toEqual(["m1"]);
    expect(pendingBatches(after)).toEqual([
      expect.objectContaining({ messageIds: ["m1"], text: "make a landing page", lastAt: AT }),
    ]);
    const empty = unsendWaitingMessage(after, { groupId: "team", messageId: "m1" });
    expect(pendingBatches(empty)).toEqual([]);
  });

  it("leaves a message that was already sent", () => {
    const sent = startGroupRequest(queuedTwice(), {
      groupId: "team",
      agentId: "deputy",
      text: "make a landing page",
      requestId: "m2",
      at: AT2,
      batchedMessageIds: ["m1", "m2"],
    });
    expect(unsendWaitingMessage(sent, { groupId: "team", messageId: "m2" })).toBe(sent);
  });
});
