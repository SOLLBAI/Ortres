import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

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
    runtime: "Codex Â· gpt-5",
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
    subtitle: "2 members â€¢ 1 tasks",
    color: "#5b8cff",
    status: "running",
    favorite: false,
    groupId: null,
    ...overrides,
  };
}

function agentRow(
  overrides: Partial<ConversationRow> & Pick<ConversationRow, "key" | "id" | "name">,
): ConversationRow {
  return {
    kind: "agent",
    subtitle: "Designer",
    color: "#5b8cff",
    status: "idle",
    favorite: false,
    groupId: null,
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
      onEditAgent={() => {}}
      onDeleteAgent={() => {}}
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

it("shows a tooltip that matches each add button's label without blocking the click", async () => {
  const onNewAgent = vi.fn();
  const onNewTeam = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={onNewAgent}
      onNewTeam={onNewTeam}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      onEditAgent={() => {}}
      onDeleteAgent={() => {}}
    />,
  );

  const addAgent = screen.getByRole("button", { name: "New agent" });
  await userEvent.hover(addAgent);
  await expect.element(page.getByText("New agent", { exact: true })).toBeVisible();
  await userEvent.click(addAgent);
  expect(onNewAgent).toHaveBeenCalledOnce();

  const addTeam = screen.getByRole("button", { name: "New agent team" });
  await userEvent.hover(addTeam);
  await expect.element(page.getByText("New agent team", { exact: true })).toBeVisible();
  await userEvent.click(addTeam);
  expect(onNewTeam).toHaveBeenCalledOnce();
});

it("shows the same tooltip on keyboard focus", async () => {
  await using screen = await render(list([]));

  screen.getByRole("textbox").element().focus();
  await userEvent.keyboard("{Tab}");

  await expect.element(screen.getByRole("button", { name: "New agent" })).toHaveFocus();
  await expect.element(page.getByText("New agent", { exact: true })).toBeVisible();
});

it("renders a custom emoji avatar in place of the initials", async () => {
  await using screen = await render(
    list([agentRow({ key: "agent:fox", id: "fox", name: "Fox Agent", avatar: "🦊" })]),
  );

  await expect.element(screen.getByText("🦊")).toBeVisible();
});

it("renders an uploaded image avatar in a circle", async () => {
  const image =
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
  await using screen = await render(
    list([agentRow({ key: "agent:image", id: "image", name: "Image Agent", avatar: image })]),
  );

  const avatar = screen.container.querySelector('img[alt=""]');
  expect(avatar).not.toBeNull();
  expect(avatar!.getAttribute("src")).toBe(image);
  expect(avatar!.parentElement?.className).toContain("rounded-full");
});

it("keeps the row actions beside the row button and opens Edit from its menu", async () => {
  const onSelect = vi.fn();
  const onEditAgent = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[
        agentRow({
          key: "agent:backend",
          id: "backend",
          name: "Backend",
          subtitle: "Engineer",
        }),
      ]}
      selectedKey="agent:backend"
      onSelect={onSelect}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      onEditAgent={onEditAgent}
      onDeleteAgent={() => {}}
    />,
  );

  const row = screen.container.querySelector<HTMLButtonElement>('button[aria-current="true"]');
  const trigger = document.querySelector('button[aria-label="Actions for Backend"]');
  expect(row).not.toBeNull();
  expect(trigger).not.toBeNull();
  expect(row!.contains(trigger)).toBe(false);

  await userEvent.click(row!);
  expect(onSelect).toHaveBeenCalledWith(
    expect.objectContaining({ key: "agent:backend", id: "backend" }),
  );

  await userEvent.click(screen.getByRole("button", { name: "Actions for Backend" }));
  await expect.element(page.getByRole("menuitem", { name: "Edit agent" })).toBeVisible();
  await userEvent.click(page.getByRole("menuitem", { name: "Edit agent" }));
  expect(onEditAgent).toHaveBeenCalledWith("backend");
});

it("disables deleting a team member and shows the reason in the row menu", async () => {
  await using screen = await render(
    <AgentsConversationList
      rows={[
        agentRow({
          key: "agent:reviewer",
          id: "reviewer",
          name: "Reviewer",
          subtitle: "QA",
          groupId: "team-1",
        }),
      ]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      onEditAgent={() => {}}
      onDeleteAgent={() => {}}
    />,
  );

  await userEvent.click(screen.getByRole("button", { name: "Actions for Reviewer" }));
  await expect.element(page.getByRole("menuitem", { name: /Delete agent/ })).toBeVisible();
  const deleteItem = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (element) => element.textContent?.includes("Delete agent"),
  );
  expect(deleteItem).toBeDefined();
  expect(deleteItem!.getAttribute("data-disabled")).not.toBeNull();
  await expect.element(page.getByText("Remove this agent from its team first")).toBeVisible();
});
