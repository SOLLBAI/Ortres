import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { AgentsConversationList, type ConversationRow } from "./AgentsConversationList";
import type { TeamSession } from "./workspaceChat";

const startedAt = "2026-12-02T10:00:00.000Z";

function session(
  overrides: Partial<TeamSession> & Pick<TeamSession, "agentId" | "name">,
): TeamSession {
  return {
    color: "#5b8cff",
    runtime: "Codex · gpt-5",
    status: "running",
    taskTitle: "API login",
    progress: 60,
    startedAt,
    ...overrides,
  };
}

function groupRow(
  overrides: Partial<ConversationRow> & Pick<ConversationRow, "key" | "id" | "name">,
): ConversationRow {
  return {
    kind: "group",
    subtitle: "2 members • 1 tasks",
    color: "#5b8cff",
    status: "running",
    favorite: false,
    ...overrides,
  };
}

function list(rows: ReadonlyArray<ConversationRow>, onOpenSession = vi.fn()) {
  return (
    <AgentsConversationList
      rows={rows}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={onOpenSession}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
    />
  );
}

it("lists each group's running sessions underneath it and opens one on click", async () => {
  const onOpenSession = vi.fn();
  await using screen = await render(
    list(
      [
        groupRow({
          key: "group:dev",
          id: "dev",
          name: "Development Team",
          sessions: [session({ agentId: "agent-a", name: "Backend" })],
        }),
        groupRow({
          key: "group:research",
          id: "research",
          name: "Research Team",
          sessions: [
            session({
              agentId: "agent-b",
              name: "Frontend",
              taskTitle: "Dashboard shell",
              progress: 25,
            }),
          ],
        }),
      ],
      onOpenSession,
    ),
  );

  const text = screen.container.textContent ?? "";
  expect(text).toContain("Backend");
  expect(text).toContain("API login");
  expect(text).toContain("Frontend");
  expect(text).toContain("Dashboard shell");

  // A session is nested under its own group, never under the neighbouring one.
  expect(text.indexOf("Backend")).toBeLessThan(text.indexOf("Research Team"));
  expect(text.indexOf("Research Team")).toBeLessThan(text.indexOf("Frontend"));

  await userEvent.click(screen.getByRole("button", { name: /Open Backend's session/ }));
  expect(onOpenSession).toHaveBeenCalledWith("agent-a");
});

it("collapses and reopens the nested session list", async () => {
  await using screen = await render(
    list([
      groupRow({
        key: "group:dev",
        id: "dev",
        name: "Development Team",
        sessions: [session({ agentId: "agent-a", name: "Backend" })],
      }),
    ]),
  );

  expect(screen.container.textContent).toContain("API login");
  await userEvent.click(screen.getByRole("button", { name: /Sessions/ }));
  expect(screen.container.textContent).not.toContain("API login");
  await userEvent.click(screen.getByRole("button", { name: /Sessions/ }));
  expect(screen.container.textContent).toContain("API login");
});

it("hides the nested list when no agent is working", async () => {
  await using screen = await render(
    list([
      groupRow({
        key: "group:dev",
        id: "dev",
        name: "Development Team",
        sessions: [],
        restingCount: 3,
      }),
    ]),
  );

  expect(screen.container.textContent).toContain("Development Team");
  expect(screen.container.textContent).not.toContain("API login");
  expect(screen.container.querySelector("button[aria-expanded]")).toBeNull();
});
