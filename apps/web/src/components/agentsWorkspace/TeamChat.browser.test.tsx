import { expect, it } from "vite-plus/test";

import "~/index.css";

import { render } from "../../../test/render";
import { TeamChat } from "./TeamChat";
import type { WorkspaceMessage } from "./types";
import { createAgent } from "./workspaceData";

const at = "2026-01-01T10:00:00.000Z";
const backend = {
  ...createAgent({ name: "Backend", role: "Engineer" }),
  id: "backend",
  groupId: "team",
};

const messages: ReadonlyArray<WorkspaceMessage> = [
  {
    id: "req-1",
    role: "user",
    text: "Please add the OAuth callback",
    at,
    recipientId: "backend",
    requestId: "req-1",
  },
  {
    id: "session-1",
    role: "agent",
    text: "Internal tool output",
    at,
    senderId: "backend",
    requestId: "req-1",
    visibility: "session",
  },
  {
    id: "partial-1",
    role: "agent",
    text: "Partial update",
    at,
    senderId: "backend",
    requestId: "req-1",
  },
  {
    id: "final-1",
    role: "agent",
    text: "Done: Please add the OAuth callback",
    at,
    senderId: "backend",
    requestId: "req-1",
    replyToId: "req-1",
    visibility: "group",
    final: true,
  },
  {
    id: "legacy-1",
    role: "agent",
    text: "Old answer from before the contract",
    at,
    senderId: "backend",
  },
];

it("shows the request and only the final answer, with a reply quote", async () => {
  await using screen = await render(
    <TeamChat
      members={[backend]}
      leader={backend}
      messages={messages}
      onSendMessage={() => {}}
      onOpenTasks={() => {}}
      onOpenAgent={() => {}}
    />,
  );

  const text = screen.container.textContent ?? "";
  expect(text).toContain("to @Backend");
  expect(text).toContain("Done: Please add the OAuth callback");
  expect(text).toContain("Old answer from before the contract");
  // Session-only and unfinished agent messages never reach the group channel.
  expect(text).not.toContain("Internal tool output");
  expect(text).not.toContain("Partial update");
  // The final answer quotes the request it replies to.
  expect(screen.container.querySelector(".line-clamp-2")).not.toBeNull();
});
