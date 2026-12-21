import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { dismissContextMenu } from "~/contextMenuFallback";
import { render } from "../../../test/render";
import { AgentsConversationList, type ConversationRow } from "./AgentsConversationList";
import type { TeamSession } from "./workspaceChat";

const waitingShells = vi.hoisted(() => ({ ids: [] as string[], profile: [] as object[] }));
vi.mock("~/state/entities", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/state/entities")>()),
  useQuietThreadShells: () => [
    ...waitingShells.ids.map((id) => ({
      id,
      hasPendingApprovals: true,
      hasPendingUserInput: false,
    })),
    ...waitingShells.profile,
  ],
}));

function dismissMenus() {
  return { [Symbol.dispose]: () => dismissContextMenu() };
}

const startedAt = "2026-12-02T10:00:00.000Z";

function session(
  overrides: Partial<TeamSession> & Pick<TeamSession, "agentId" | "name">,
): TeamSession {
  return {
    threadId: null,
    color: "#5b8cff",
    runtime: "Codex · gpt-5",
    status: "running",
    role: "Engineer",
    badge: null,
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
    groupId: null,
    ...overrides,
  } as ConversationRow;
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
  } as ConversationRow;
}
function list(rows: ReadonlyArray<ConversationRow>, onOpenSession = vi.fn(), readOnly = false) {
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
      readOnly={readOnly}
    />
  );
}

it("lets a long team name win over the status pill, which shrinks to a dot (#962)", async () => {
  await using screen = await render(
    <div style={{ width: 220 }}>
      {list([
        groupRow({
          key: "group:github-issue-team",
          id: "github-issue-team",
          name: "Github Issue Team",
          status: "attention",
        }),
      ])}
    </div>,
  );

  const name = screen.getByText("Github Issue Team").element();
  expect(name.scrollWidth).toBeLessThanOrEqual(name.clientWidth + 1);
  expect(screen.getByText("Needs attention").query()).toBeNull();
});

it("keeps recently deleted teams folded at the bottom, with a countdown and undo", async () => {
  const onUndoDelete = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      deletedRows={[
        {
          ...groupRow({ key: "group:dev", id: "dev", name: "Development Team" }),
          deletedAt: "2999-01-01T00:00:00.000Z",
        },
      ]}
      onUndoDelete={onUndoDelete}
    />,
  );

  // Folded under the list until its arrow opens it.
  const toggle = screen.getByRole("button", { name: /Recently deleted/ });
  await expect.element(toggle).toHaveAttribute("aria-expanded", "false");
  expect(screen.getByText("Development Team").query()).toBeNull();
  await userEvent.click(toggle);
  await expect.element(screen.getByText("Development Team")).toBeVisible();
  expect(screen.getByText(/Deletes in /)).not.toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Undo" }));
  expect(onUndoDelete).toHaveBeenCalledWith("dev");
});

it("lists each group's running sessions underneath it and opens one on click", async () => {
  const onOpenSession = vi.fn();
  await using screen = await render(
    list(
      [
        groupRow({
          key: "group:dev",
          id: "dev",
          name: "Development Team",
          sessions: [session({ agentId: "agent-a", name: "Backend", threadId: "thread-a" })],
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

  await userEvent.click(screen.getByRole("button", { name: /View Backend's session/ }));
  expect(onOpenSession).toHaveBeenCalledWith("agent-a");
  // A member without a session has nothing to view and no chat to fall back to.
  await expect
    .element(screen.getByRole("button", { name: /Frontend has no session yet/ }))
    .toHaveAttribute("aria-disabled", "true");
});

it("shows the manager badge, the task, and the model instead of the role", async () => {
  await using screen = await render(
    list([
      groupRow({
        key: "group:dev",
        id: "dev",
        name: "Development Team",
        sessions: [
          session({
            agentId: "manager",
            name: "Kilo Code 8",
            threadId: "thread-manager",
            role: "Project Manager",
            badge: "manager",
            runtime: "Cursor · composer",
            taskTitle: "Coordinate the team",
          }),
          session({
            agentId: "writer",
            name: "Kilo Code 2",
            role: "Content writer",
            taskTitle: "Fix GitHub issue #46 trên SOLLBAI",
          }),
        ],
      }),
    ]),
  );

  const text = screen.container.textContent ?? "";
  expect(text).toContain("Manager");
  expect(text).toContain("Coordinate the team");
  expect(text).toContain("Fix GitHub issue #46 trên SOLLBAI");
  // The role repeats on every row and pushed the model out; the tooltip still has it.
  expect(text).not.toContain("Project Manager");
  expect(text).not.toContain("Content writer");

  await userEvent.hover(screen.getByRole("button", { name: "View Kilo Code 8's session" }));
  await expect.element(page.getByText("Cursor · composer")).toBeVisible();
  await expect.element(page.getByText("Project Manager")).toBeVisible();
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

  // No separate "Sessions" header: the team row's own small arrow folds the list.
  expect(screen.container.textContent).toContain("API login");
  expect(screen.container.textContent).not.toMatch(/sessions?$/im);
  await userEvent.click(screen.getByRole("button", { name: "Hide Development Team's sessions" }));
  expect(screen.container.textContent).not.toContain("API login");
  await userEvent.click(screen.getByRole("button", { name: "Show Development Team's sessions" }));
  expect(screen.container.textContent).toContain("API login");
});

it("keeps idle members listed under the team, and hides the list for a team with no members", async () => {
  await using screen = await render(
    list([
      groupRow({
        key: "group:dev",
        id: "dev",
        name: "Development Team",
        sessions: [
          session({ agentId: "agent-a", name: "Backend" }),
          session({
            agentId: "agent-b",
            name: "QA",
            status: "idle",
            taskTitle: null,
            startedAt: null,
          }),
        ],
      }),
      groupRow({ key: "group:empty", id: "empty", name: "Empty Team", sessions: [] }),
    ]),
  );

  const text = screen.container.textContent ?? "";
  expect(text).toContain("QA");
  expect(text).toContain("No session yet");
  const dots = [...screen.container.querySelectorAll("[data-activity]")].map((dot) =>
    dot.getAttribute("data-activity"),
  );
  expect(dots).toEqual(["running", "none"]);
  expect(screen.container.querySelector('[data-activity="running"]')?.className).toContain(
    "bg-success",
  );
  // Only the team with members gets an arrow.
  expect(screen.container.querySelectorAll("button[aria-expanded]")).toHaveLength(1);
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

it("disables creating agents and teams in a read-only session", async () => {
  await using screen = await render(list([], vi.fn(), true));

  await expect.element(screen.getByRole("button", { name: "New agent" })).toBeDisabled();
  await expect.element(screen.getByRole("button", { name: "New agent team" })).toBeDisabled();
});

it("opens one right-click menu on an agent row, with no old actions button", async () => {
  using _menu = dismissMenus();
  const onPinRow = vi.fn();
  const onEditAgent = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[agentRow({ key: "agent:fox", id: "fox", name: "Fox Agent" })]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      onEditAgent={onEditAgent}
      onDeleteAgent={() => {}}
      onPinRow={onPinRow}
    />,
  );

  // The row's own menu replaces the hover-only ⋯ button.
  expect(screen.getByRole("button", { name: /Actions for/ }).query()).toBeNull();

  const row = screen.getByText("Fox Agent").element().closest("button")!;
  await userEvent.click(row, { button: "right" });

  await expect.element(page.getByRole("menuitem", { name: /Edit agent/ })).toBeVisible();
  await expect
    .element(page.getByRole("menuitem", { name: /Delete agent/ }))
    .toHaveAttribute("aria-disabled", "false");
  await userEvent.click(page.getByRole("menuitem", { name: /Pin to top/ }));
  expect(onPinRow).toHaveBeenCalledWith(expect.objectContaining({ id: "fox" }));

  await userEvent.keyboard("{Escape}");
  await userEvent.click(row, { button: "right" });
  await userEvent.click(page.getByRole("menuitem", { name: /Edit agent/ }));
  expect(onEditAgent).toHaveBeenCalledWith("fox");
});

it("disables deleting an agent that is still in a team, and says why", async () => {
  using _menu = dismissMenus();
  await using screen = await render(
    <AgentsConversationList
      rows={[agentRow({ key: "agent:fox", id: "fox", name: "Fox Agent", groupId: "team-1" })]}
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

  const row = screen.getByText("Fox Agent").element().closest("button")!;
  await userEvent.click(row, { button: "right" });

  await expect
    .element(page.getByRole("menuitem", { name: /Delete agent/ }))
    .toHaveAttribute("aria-disabled", "true");
  await expect.element(page.getByText("Remove it from its team first")).toBeVisible();
});

it("opens a team's own menu with overview, pin, sessions and dissolve", async () => {
  using _menu = dismissMenus();
  const onDissolveTeam = vi.fn();
  const onPinRow = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[
        groupRow({
          key: "group:dev",
          id: "dev",
          name: "Development Team",
          editable: true,
          sessions: [session({ agentId: "agent-a", name: "Backend", threadId: "thread-a" })],
        }),
      ]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      onPinRow={onPinRow}
      onEditTeam={() => {}}
      onDissolveTeam={onDissolveTeam}
    />,
  );

  const row = screen.getByText("Development Team").element().closest("button")!;
  await userEvent.click(row, { button: "right" });

  const menuLabels = [...page.getByRole("menu").element().querySelectorAll("button")].map(
    (button) => button.textContent,
  );
  expect(menuLabels).toEqual([
    "Open team chat",
    "Team overview",
    "Edit team",
    "Pin to top",
    "Hide sessions",
    "Dissolve team",
  ]);
  await userEvent.click(page.getByRole("menuitem", { name: /Dissolve team/ }));
  expect(onDissolveTeam).toHaveBeenCalledWith(expect.objectContaining({ id: "dev" }));
});

it("opens a member session's menu from the team box", async () => {
  using _menu = dismissMenus();
  const onRemoveFromTeam = vi.fn();
  const onEditAgent = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[
        groupRow({
          key: "group:dev",
          id: "dev",
          name: "Development Team",
          sessions: [session({ agentId: "agent-a", name: "Backend", threadId: "thread-a" })],
        }),
      ]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
      onEditAgent={onEditAgent}
      onRemoveFromTeam={onRemoveFromTeam}
    />,
  );

  const sessionRow = screen.getByText("Backend").element().closest("button")!;
  await userEvent.click(sessionRow, { button: "right" });

  await userEvent.click(page.getByRole("menuitem", { name: /Remove from team/ }));
  expect(onRemoveFromTeam).toHaveBeenCalledWith("agent-a");
  await userEvent.click(sessionRow, { button: "right" });
  await userEvent.click(page.getByRole("menuitem", { name: /Edit agent/ }));
  expect(onEditAgent).toHaveBeenCalledWith("agent-a");
});

it("explains teams and offers both ways to start when there are no agents", async () => {
  const onNewTeam = vi.fn();
  await using screen = await render(
    <AgentsConversationList
      rows={[]}
      selectedKey={null}
      onSelect={() => {}}
      onNewAgent={() => {}}
      onNewTeam={onNewTeam}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
    />,
  );
  await expect.element(screen.getByText("Start with a team")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Create a team" }));
  expect(onNewTeam).toHaveBeenCalledOnce();
  await expect.element(screen.getByRole("button", { name: "Create one agent" })).toBeVisible();
});

it("lists a lone agent's work sessions under its row, and starts a new one from +", async () => {
  waitingShells.profile = [
    {
      id: "thread-login",
      environmentId: "environment-1",
      projectId: "project-1",
      title: "Review the login flow",
      agentProfileId: "profile-fox",
      archivedAt: null,
      deletedAt: null,
      tags: [],
      lineage: { relationshipToParent: null },
      latestUserMessageAt: startedAt,
      updatedAt: startedAt,
      hasPendingApprovals: false,
      hasPendingUserInput: false,
      runtime: null,
    },
  ];
  const onOpenAgentSession = vi.fn();
  const onNewAgentSession = vi.fn();
  try {
    await using screen = await render(
      <AgentsConversationList
        rows={[
          agentRow({
            key: "agent:fox",
            id: "fox",
            name: "Fox Agent",
            profileId: "profile-fox",
            sessions: [session({ agentId: "fox", name: "Fox Agent", threadId: "thread-fox" })],
          }),
        ]}
        selectedKey={null}
        onSelect={() => {}}
        onNewAgent={() => {}}
        onNewTeam={() => {}}
        onOpenSession={() => {}}
        onPauseSession={() => {}}
        onResumeSession={() => {}}
        projectTitle={() => "web"}
        onOpenAgentSession={onOpenAgentSession}
        onNewAgentSession={onNewAgentSession}
      />,
    );

    // The row is the agent's main chat, so its own session is not listed again under it.
    expect(screen.container.textContent).not.toContain("API login");
    await userEvent.click(screen.getByText("Review the login flow"));
    expect(onOpenAgentSession.mock.calls[0]?.[1]).toMatchObject({ id: "thread-login" });

    await userEvent.click(screen.getByRole("button", { name: "Hide Fox Agent's sessions" }));
    expect(screen.container.textContent).not.toContain("Review the login flow");

    await userEvent.click(screen.getByRole("button", { name: "New session with Fox Agent" }));
    expect(onNewAgentSession).toHaveBeenCalledWith(expect.objectContaining({ id: "fox" }));
  } finally {
    waitingShells.profile = [];
  }
});

it("marks a team whose member waits on the user, and filters to it", async () => {
  waitingShells.ids = ["thread-bao"];
  await using screen = await render(
    list([
      groupRow({
        key: "group:dev",
        id: "dev",
        name: "Dev Team",
        sessions: [session({ agentId: "bao", name: "Bao", threadId: "thread-bao" })],
      }),
      groupRow({ key: "group:ops", id: "ops", name: "Ops Team" }),
    ]),
  );
  try {
    await expect.element(screen.getByText("Needs you", { exact: true })).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: "Needs you (1)" }));
    expect(screen.container.textContent).toContain("Dev Team");
    expect(screen.container.textContent).not.toContain("Ops Team");
  } finally {
    waitingShells.ids = [];
  }
});

it("lists teams of every folder in one list, with no folder picker in the header", async () => {
  const onSelect = vi.fn();
  const otherTeam = groupRow({
    key: "environment-1:two|group:ops",
    id: "ops",
    name: "Ops Team",
    projectKey: "environment-1:two",
  });
  await using screen = await render(
    <AgentsConversationList
      rows={[groupRow({ key: "group:dev", id: "dev", name: "Dev Team" }), otherTeam]}
      selectedKey={null}
      onSelect={onSelect}
      onNewAgent={() => {}}
      onNewTeam={() => {}}
      onOpenSession={() => {}}
      onPauseSession={() => {}}
      onResumeSession={() => {}}
    />,
  );

  await expect.element(screen.getByText("Ops Team", { exact: true })).toBeVisible();
  expect(screen.container.textContent).toContain("Dev Team");
  expect(page.getByRole("button", { name: "Change project" }).query()).toBeNull();
  await userEvent.click(screen.getByText("Ops Team", { exact: true }));

  expect(onSelect).toHaveBeenCalledWith(otherTeam);
});
