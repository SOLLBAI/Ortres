import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import { useState } from "react";

import { render } from "../../../test/render";
import { TeamOverview } from "./TeamOverview";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";
import { createAgent } from "./workspaceData";
import { teamWorkflowLockReason } from "./workflowLock";

const onOpenAgent = vi.fn();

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
      onOpenAgent={onOpenAgent}
      onClose={() => {}}
      onUpdateAgent={() => {}}
      onUpdateGroup={onUpdateGroup}
      onDesignWorkflow={workflow?.onDesignWorkflow}
      workflowLockReason={workflow?.workflowLockReason ?? null}
      onDissolveTeam={onDissolveTeam}
    />
  );
}

describe("team overview", () => {
  it("keeps settings out of the overview; they have their own window", async () => {
    await using screen = await render(
      overview(
        () => {},
        () => {},
        { ...group, ownerIsUser: true },
      ),
    );

    expect(screen.getByRole("tab", { name: "Settings" }).query()).toBeNull();
    await expect
      .element(screen.getByRole("tab", { name: "Members" }))
      .toHaveAttribute("aria-selected", "true");
    expect(screen.getByText("What the manager always does").query()).toBeNull();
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

describe("failed members filter (#956)", () => {
  function FailedFilterHarness() {
    const [failedOnly, setFailedOnly] = useState(true);
    return (
      <TeamOverview
        group={group}
        agent={null}
        members={[
          createAgent({ name: "Broken Member", status: "failed", groupId: "team-1" }),
          createAgent({ name: "Healthy Member", status: "idle", groupId: "team-1" }),
        ]}
        leader={null}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[]}
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        failedOnly={failedOnly}
        onFailedOnlyChange={setFailedOnly}
      />
    );
  }

  it("shows only failed members while filtered and clears back to all", async () => {
    await using screen = await render(<FailedFilterHarness />);

    expect(screen.getByText("Broken Member").query()).not.toBeNull();
    expect(screen.getByText("Healthy Member").query()).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Show all members" }));

    expect(screen.getByText("Broken Member").query()).not.toBeNull();
    expect(screen.getByText("Healthy Member").query()).not.toBeNull();
    expect(screen.getByRole("button", { name: "Show all members" }).query()).toBeNull();
  });
});

describe("team avatar", () => {
  it("shows a custom team avatar", async () => {
    await using screen = await render(overview(() => {}, vi.fn(), { ...group, avatar: "🎨" }));

    await expect.element(screen.getByText("🎨")).toBeVisible();
  });

  it("changes the team avatar from the Edit team dialog", async () => {
    await page.viewport(720, 900);
    const onUpdateGroup = vi.fn();
    await using screen = await render(overview(() => {}, onUpdateGroup));

    await userEvent.click(screen.getByRole("button", { name: "Change team avatar" }));
    await expect.element(page.getByRole("dialog", { name: "Edit team" })).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Use 🦊 as the avatar" }));
    await userEvent.click(page.getByRole("button", { name: "Save" }));

    expect(onUpdateGroup).toHaveBeenCalledWith("team-1", {
      avatar: "🦊",
      name: "Development Team",
      description: "",
    });
  });
});

describe("edit team", () => {
  function Harness({
    onUpdateGroup,
    teams,
    readOnly = false,
  }: {
    onUpdateGroup: (id: string, patch: Partial<WorkspaceGroup>) => void;
    teams?: ReadonlyArray<Pick<WorkspaceGroup, "id" | "name">>;
    readOnly?: boolean;
  }) {
    const [current, setCurrent] = useState<WorkspaceGroup>({
      ...group,
      ownerIsUser: true,
    });
    return (
      <TeamOverview
        group={current}
        agent={null}
        members={[]}
        leader={null}
        teams={teams}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[]}
        onOpenAgent={onOpenAgent}
        readOnly={readOnly}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={(id, patch) => {
          setCurrent((existing) => ({ ...existing, ...patch }));
          onUpdateGroup(id, patch);
        }}
        onDissolveTeam={() => {}}
      />
    );
  }

  it("renames the team from the pencil and shows the new name", async () => {
    const onUpdateGroup = vi.fn();
    await using screen = await render(<Harness onUpdateGroup={onUpdateGroup} />);

    await userEvent.click(screen.getByRole("button", { name: "Rename team" }));
    const dialog = page.getByRole("dialog", { name: "Edit team" });
    await expect.element(dialog).toBeVisible();
    const name = page.getByRole("textbox", { name: "Team name" });
    await userEvent.fill(name, "Frontend Team");
    await userEvent.click(page.getByRole("button", { name: "Save" }));

    expect(onUpdateGroup).toHaveBeenCalledWith("team-1", {
      name: "Frontend Team",
      description: "",
      avatar: undefined,
    });
    await expect.element(screen.getByText("Frontend Team")).toBeVisible();
  });

  it("refuses an empty name and Cancel keeps the old one", async () => {
    const onUpdateGroup = vi.fn();
    await using screen = await render(<Harness onUpdateGroup={onUpdateGroup} />);

    await userEvent.click(screen.getByRole("button", { name: "Rename team" }));
    const name = page.getByRole("textbox", { name: "Team name" });
    await userEvent.clear(name);
    await expect.element(page.getByRole("alert")).toHaveTextContent("Give the team a name.");
    await expect.element(page.getByRole("button", { name: "Save" })).toBeDisabled();

    await userEvent.click(page.getByRole("button", { name: "Cancel" }));
    await expect.element(page.getByRole("dialog", { name: "Edit team" })).not.toBeInTheDocument();
    await expect.element(screen.getByText("Development Team")).toBeVisible();
    expect(onUpdateGroup).not.toHaveBeenCalled();
  });

  it("refuses a name another team already uses", async () => {
    const onUpdateGroup = vi.fn();
    await using screen = await render(
      <Harness
        onUpdateGroup={onUpdateGroup}
        teams={[
          { id: "team-1", name: "Development Team" },
          { id: "team-2", name: "Design Team" },
        ]}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Rename team" }));
    const name = page.getByRole("textbox", { name: "Team name" });
    await userEvent.clear(name);
    await userEvent.type(name, "  design team ");
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("Another team already has this name.");
    await expect.element(page.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(onUpdateGroup).not.toHaveBeenCalled();
  });

  it("has no edit affordances in read-only mode", async () => {
    await using screen = await render(<Harness onUpdateGroup={vi.fn()} readOnly />);

    expect(screen.getByRole("button", { name: "Rename team" }).query()).toBeNull();
    expect(screen.getByRole("button", { name: "Change team avatar" }).query()).toBeNull();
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
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={onUpdateGroup}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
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
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    await expect.element(page.getByRole("menuitem", { name: "Remove from team" })).toBeVisible();
    const labels = page
      .getByRole("menuitem")
      .all()
      .map((item) => item.element().textContent);
    expect(labels.indexOf("Edit agent")).toBeLessThan(labels.indexOf("Remove from team"));
    await userEvent.click(page.getByRole("menuitem", { name: "Edit agent" }));
    // A member opens Agent details in its own window, on Settings.
    expect(onOpenAgent).toHaveBeenCalledWith("other", "settings");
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
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Mia" }));
    expect(page.getByRole("menuitem", { name: "Make manager" }).query()).toBeNull();
    await expect.element(page.getByRole("menuitem", { name: "Remove from team" })).toBeDisabled();
  });

  it("opens the full edit wizard from a member's actions", async () => {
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
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    await userEvent.click(page.getByRole("menuitem", { name: "Edit agent" }));

    // A member opens Agent details in its own window, on Settings.
    expect(onOpenAgent).toHaveBeenCalledWith("other", "settings");
  });
});

describe("member actions", () => {
  const member = (id: string, name: string): WorkspaceAgent => ({
    ...createAgent({ name, role: "Engineer", groupId: group.id }),
    id,
  });
  const manager = member("manager", "Mia");
  const other = member("other", "Olga");

  it("opens the agent editor from the first menu item, above Remove from team", async () => {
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
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    const items = page.getByRole("menuitem");
    await vi.waitFor(() => expect(items.all()).toHaveLength(3));
    await expect.element(items.nth(0)).toHaveTextContent("Edit agent");
    await expect.element(items.nth(1)).toHaveTextContent("Make manager");
    await expect.element(items.nth(2)).toHaveTextContent("Remove from team");

    await userEvent.click(page.getByRole("menuitem", { name: "Edit agent" }));
    // A member opens Agent details in its own window, on Settings.
    expect(onOpenAgent).toHaveBeenCalledWith("other", "settings");
  });

  it("offers Retry and Change model on a failed member's actions menu", async () => {
    const failedMember: WorkspaceAgent = {
      ...other,
      status: "failed",
      providerInstanceId: "p1",
      model: "model-a",
    };
    const onRetryAgent = vi.fn();
    const onChangeModel = vi.fn();
    await using screen = await render(
      <TeamOverview
        group={{ ...group, ownerIsUser: true, leaderId: manager.id, deputyId: manager.id }}
        agent={null}
        members={[manager, failedMember]}
        leader={manager}
        edges={[]}
        tasks={[]}
        events={[]}
        providerOptions={[
          {
            id: "p1",
            label: "Provider",
            models: [
              { slug: "model-a", name: "Model A" },
              { slug: "model-b", name: "Model B" },
            ],
          },
        ]}
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
        onRetryAgent={onRetryAgent}
        onChangeModel={onChangeModel}
        retryableAgentIds={new Set([failedMember.id])}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    await userEvent.click(page.getByRole("menuitem", { name: "Retry" }));
    expect(onRetryAgent).toHaveBeenCalledWith(failedMember.id);

    await userEvent.click(screen.getByRole("button", { name: "Actions for Olga" }));
    await userEvent.click(page.getByRole("menuitem", { name: "Change model" }));
    await userEvent.click(page.getByRole("menuitem", { name: "Model B" }));
    expect(onChangeModel).toHaveBeenCalledWith(failedMember.id, "model-b");
  });

  it("keeps Edit agent enabled on the manager even though Remove is blocked", async () => {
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
        onOpenAgent={onOpenAgent}
        onClose={() => {}}
        onUpdateAgent={() => {}}
        onUpdateGroup={() => {}}
        onRemoveFromTeam={() => {}}
        onDissolveTeam={() => {}}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Mia" }));
    await expect.element(page.getByRole("menuitem", { name: "Edit agent" })).toBeEnabled();
    await expect.element(page.getByRole("menuitem", { name: "Remove from team" })).toBeDisabled();
    await userEvent.click(page.getByRole("menuitem", { name: "Edit agent" }));
    expect(onOpenAgent).toHaveBeenCalledWith("manager", "settings");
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
        screen.getByText(
          "The team is running. The workflow can't be changed until it finishes. Try again after the run.",
        ),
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
