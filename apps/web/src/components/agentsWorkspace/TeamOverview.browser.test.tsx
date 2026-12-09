import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { TeamOverview } from "./TeamOverview";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";
import { createAgent } from "./workspaceData";
import { teamWorkflowLockReason } from "./workflowLock";

const group: WorkspaceGroup = {
  id: "team-1",
  name: "Development Team",
  color: "#5b8cff",
  collapsed: false,
};

function overview(
  onDissolveTeam: () => void,
  onUpdateGroup?: (id: string, patch: Partial<WorkspaceGroup>) => void,
  groupOverride?: WorkspaceGroup,
  workflow?: {
    onDesignWorkflow: () => void;
    workflowLockReason: string | null;
  },
) {
  return (
    <TeamOverview
      group={groupOverride ?? group}
      agent={null}
      members={[]}
      leader={null}
      edges={[]}
      tasks={[]}
      events={[]}
      providerOptions={[]}
      marketplaceItems={[]}
      inspectorTab="chat"
      inspectorAgent={null}
      onClose={() => {}}
      onSetInspectorTab={() => {}}
      onUpdateAgent={() => {}}
      onUpdateGroup={onUpdateGroup}
      onDesignWorkflow={workflow?.onDesignWorkflow}
      workflowLockReason={workflow?.workflowLockReason ?? null}
      onDissolveTeam={onDissolveTeam}
      onDelete={() => {}}
    />
  );
}

describe("team overview", () => {
  it("opens on the manager tab when the page asks for settings", async () => {
    await using screen = await render(
      <TeamOverview
        group={{ ...group, ownerIsUser: true }}
        agent={null}
        members={[]}
        leader={null}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[]}
        marketplaceItems={[]}
        inspectorTab="chat"
        inspectorAgent={null}
        tab="manager"
        onTabChange={() => {}}
        onClose={() => {}}
        onSetInspectorTab={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onDissolveTeam={() => {}}
        onDelete={() => {}}
      />,
    );

    await expect
      .element(screen.getByRole("tab", { name: "Manager" }))
      .toHaveAttribute("aria-selected", "true");
    await expect.element(screen.getByText("What the manager always does")).toBeVisible();
  });

  it("keeps the dissolve team button at the bottom of the panel", async () => {
    await page.viewport(1280, 800);
    const onDissolveTeam = vi.fn();
    await using screen = await render(overview(onDissolveTeam));

    const panel = screen.container.querySelector("aside");
    expect(panel).not.toBeNull();
    const button = screen.getByRole("button", { name: "Dissolve team" });
    expect(panel!.lastElementChild?.querySelector("button")?.textContent).toContain(
      "Dissolve team",
    );

    await userEvent.click(button);
    expect(onDissolveTeam).toHaveBeenCalledTimes(1);
  });
});

describe("team avatar", () => {
  it("shows a custom team avatar", async () => {
    await using screen = await render(overview(() => {}, vi.fn(), { ...group, avatar: "🎨" }));

    await expect.element(screen.getByText("🎨")).toBeVisible();
  });

  it("changes the team avatar from the overview", async () => {
    const onUpdateGroup = vi.fn();
    await using screen = await render(overview(() => {}, onUpdateGroup));

    await userEvent.click(screen.getByRole("button", { name: "Change team avatar" }));
    await userEvent.click(screen.getByRole("button", { name: "Use 🦊 as the avatar" }));

    expect(onUpdateGroup).toHaveBeenCalledWith("team-1", { avatar: "🦊" });
  });
});

describe("team manager", () => {
  const member = (id: string, name: string): WorkspaceAgent => ({
    ...createAgent({ name, role: "Engineer", groupId: group.id }),
    id,
  });
  const manager = member("manager", "Mia");
  const other = member("other", "Olga");

  it("makes another member the manager from its actions menu", async () => {
    const onUpdateGroup = vi.fn();
    await using screen = await render(
      <TeamOverview
        group={{ ...group, ownerIsUser: true, leaderId: manager.id, deputyId: manager.id }}
        agent={null}
        members={[manager, other]}
        leader={manager}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[]}
        marketplaceItems={[]}
        inspectorTab="chat"
        inspectorAgent={null}
        onClose={() => {}}
        onSetInspectorTab={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={onUpdateGroup}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
        onDelete={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    await userEvent.click(page.getByRole("menuitem", { name: "Make manager" }));

    expect(onUpdateGroup).toHaveBeenCalledWith(group.id, {
      leaderId: other.id,
      deputyId: other.id,
    });
  });

  it("edits a member from its actions menu, above Remove from team", async () => {
    const onEditAgent = vi.fn();
    await using screen = await render(
      <TeamOverview
        group={{ ...group, ownerIsUser: true, leaderId: manager.id, deputyId: manager.id }}
        agent={null}
        members={[manager, other]}
        leader={manager}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[]}
        marketplaceItems={[]}
        inspectorTab="chat"
        inspectorAgent={null}
        onClose={() => {}}
        onSetInspectorTab={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onEditAgent={onEditAgent}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
        onDelete={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    const labels = page
      .getByRole("menuitem")
      .all()
      .map((item) => item.element().textContent);
    expect(labels.indexOf("Edit agent")).toBeLessThan(labels.indexOf("Remove from team"));
    await userEvent.click(page.getByRole("menuitem", { name: "Edit agent" }));
    expect(onEditAgent).toHaveBeenCalledWith(other.id);
  });

  it("does not offer the manager its own role again", async () => {
    await using screen = await render(
      <TeamOverview
        group={{ ...group, ownerIsUser: true, leaderId: manager.id, deputyId: manager.id }}
        agent={null}
        members={[manager, other]}
        leader={manager}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[]}
        marketplaceItems={[]}
        inspectorTab="chat"
        inspectorAgent={null}
        onClose={() => {}}
        onSetInspectorTab={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
        onDelete={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Mia" }));
    expect(page.getByRole("menuitem", { name: "Make manager" }).query()).toBeNull();
    await expect.element(page.getByRole("menuitem", { name: "Remove from team" })).toBeDisabled();
  });
});

describe("team workflow lock", () => {
  it("disables Design workflow with a reason while the team works", async () => {
    const onDesignWorkflow = vi.fn();
    const reason = teamWorkflowLockReason([{ id: "a", status: "running" }], []);
    await using screen = await render(
      overview(() => {}, undefined, undefined, {
        onDesignWorkflow,
        workflowLockReason: reason,
      }),
    );

    await userEvent.click(screen.getByRole("tab", { name: "Workflow" }));
    await expect.element(screen.getByRole("button", { name: "Design workflow" })).toBeDisabled();
    await expect
      .element(
        screen.getByText("The team is working. You can edit the workflow when all work finishes."),
      )
      .toBeVisible();
  });

  it("allows Design workflow once the work finishes", async () => {
    const onDesignWorkflow = vi.fn();
    const reason = teamWorkflowLockReason([{ id: "a", status: "completed" }], []);
    await using screen = await render(
      overview(() => {}, undefined, undefined, {
        onDesignWorkflow,
        workflowLockReason: reason,
      }),
    );

    await userEvent.click(screen.getByRole("tab", { name: "Workflow" }));
    const button = screen.getByRole("button", { name: "Design workflow" });
    await expect.element(button).toBeEnabled();
    await userEvent.click(button);
    expect(onDesignWorkflow).toHaveBeenCalledTimes(1);
  });
});
