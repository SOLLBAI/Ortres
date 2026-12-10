import {
  MessageId,
  RunId,
  TurnItemId,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
} from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import { v2Projection, v2ThreadId } from "./orchestrationV2TestFixtures.ts";
import {
  applyThreadRunDetailsEvent,
  mergeThreadRunDetailsItems,
  threadRunDetailsFromProjection,
} from "./threadRunDetails.ts";

function run(index: number, status: OrchestrationV2Run["status"]): OrchestrationV2Run {
  return {
    id: RunId.make(`run-${index}`),
    threadId: v2ThreadId,
    ordinal: index,
    userMessageId: MessageId.make(`user-${index}`),
    status,
  } as OrchestrationV2Run;
}

function message(index: number, runId: OrchestrationV2Run["id"], text: string) {
  return {
    id: MessageId.make(`message-${index}`),
    threadId: v2ThreadId,
    runId,
    nodeId: null,
    role: "assistant" as const,
    text,
    attachments: [],
    streaming: false,
    createdBy: "agent" as const,
    creationSource: "provider" as const,
    createdAt: v2Projection.updatedAt,
    updatedAt: v2Projection.updatedAt,
  };
}

function toolItem(
  index: number,
  runId: OrchestrationV2Run["id"],
  toolName: string,
): OrchestrationV2TurnItem {
  return {
    id: TurnItemId.make(`tool-${index}`),
    threadId: v2ThreadId,
    runId,
    nodeId: null,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: index,
    status: "completed",
    title: null,
    startedAt: v2Projection.updatedAt,
    completedAt: v2Projection.updatedAt,
    updatedAt: v2Projection.updatedAt,
    type: "dynamic_tool",
    toolName,
    input: { tasks: [{ to: "Member", task: "Do it" }] },
    output: { ok: true },
  } as OrchestrationV2TurnItem;
}

function projectionWith(
  runs: ReadonlyArray<OrchestrationV2Run>,
  messages: OrchestrationV2ThreadProjection["messages"],
  turnItems: ReadonlyArray<OrchestrationV2TurnItem>,
): OrchestrationV2ThreadProjection {
  return { ...v2Projection, runs, messages, turnItems };
}

describe("threadRunDetails", () => {
  it("keeps the active run and the latest three, not the whole transcript", () => {
    const runs = [1, 2, 3, 4, 5].map((index) => run(index, "completed"));
    const messages = runs.map((entry, index) => message(index, entry.id, `answer ${index}`));
    const turnItems = runs.map((entry, index) => toolItem(index, entry.id, "team_handoff"));
    const details = threadRunDetailsFromProjection(projectionWith(runs, messages, turnItems));

    expect(details.runs.map((entry) => entry.id)).toEqual(runs.map((entry) => entry.id));
    expect(details.messages.map((entry) => entry.id)).toEqual([
      MessageId.make("message-2"),
      MessageId.make("message-3"),
      MessageId.make("message-4"),
    ]);
    expect(details.turnItems.map((entry) => entry.id)).toEqual([
      TurnItemId.make("tool-2"),
      TurnItemId.make("tool-3"),
      TurnItemId.make("tool-4"),
    ]);
  });

  it("keeps an active run's items even when the projection window no longer holds them", () => {
    const active = run(1, "running");
    const latest = run(2, "completed");
    const projection = projectionWith([active, latest], [], []);
    const details = threadRunDetailsFromProjection(projection);
    const handoff = toolItem(1, active.id, "team_handoff");

    const next = applyThreadRunDetailsEvent(
      details,
      {
        id: "event-1" as never,
        type: "turn-item.updated",
        threadId: v2ThreadId,
        occurredAt: v2Projection.updatedAt,
        payload: handoff,
      },
      projection,
    );

    expect(next.turnItems.map((entry) => entry.id)).toEqual([TurnItemId.make("tool-1")]);
    expect(next.turnItems[0]).toMatchObject({
      toolName: "team_handoff",
      input: { tasks: [{ to: "Member", task: "Do it" }] },
    });
  });

  it("replaces a streamed answer by message id and merges older items once", () => {
    const active = run(1, "running");
    const first = message(1, active.id, "Hel");
    const projection = projectionWith([active], [first], []);
    const details = threadRunDetailsFromProjection(projection);
    const streamed = {
      ...first,
      text: "Hello",
      streaming: true,
    };
    const withStream = applyThreadRunDetailsEvent(
      details,
      {
        id: "event-2" as never,
        type: "message.updated",
        threadId: v2ThreadId,
        occurredAt: v2Projection.updatedAt,
        payload: streamed,
      },
      projection,
    );
    expect(withStream.messages).toHaveLength(1);
    expect(withStream.messages[0]?.text).toBe("Hello");

    const older = toolItem(2, active.id, "team_handoff");
    const merged = mergeThreadRunDetailsItems(withStream, [older]);
    expect(merged.turnItems.map((entry) => entry.id)).toEqual([TurnItemId.make("tool-2")]);
    expect(mergeThreadRunDetailsItems(merged, [older])).toBe(merged);
  });
});
