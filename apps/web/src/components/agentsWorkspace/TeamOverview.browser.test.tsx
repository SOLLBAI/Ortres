import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { ConfirmDialogHost } from "../ConfirmDialogHost";
import { render } from "../../../test/render";
import { TeamOverview } from "./TeamOverview";
import type { WorkspaceAgent, WorkspaceGroup, WorkspaceTask } from "./types";
import { createAgent } from "./workspaceData";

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
      messageLog={{}}
      projectTitle="Project"
      workspaceRoot="/workspace"
      providerOptions={[]}
      marketplaceItems={[]}
      inspectorTab="chat"
      inspectorAgent={null}
      onClose={() => {}}
      onSetInspectorTab={() => {}}
      onUpdateAgent={() => {}}
      onUpdateGroup={onUpdateGroup}
      onAddMessage={() => {}}
      onAddChild={() => {}}
      onDissolveTeam={onDissolveTeam}
      onDelete={() => {}}
      onPause={() => {}}
      onRun={() => {}}
    />
  );
}

describe("team overview", () => {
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

describe("removing a member from a team", () => {
  const teamGroup: WorkspaceGroup = {
    ...group,
    leaderId: "deputy",
    deputyId: "deputy",
  };
  const deputy = {
    ...createAgent({ name: "Coordinator", role: "Project Manager" }),
    id: "deputy",
    groupId: teamGroup.id,
    status: "idle" as const,
    parentId: null,
  };
  const reviewer = {
    ...createAgent({ name: "Reviewer", role: "QA Agent" }),
    id: "reviewer",
    groupId: teamGroup.id,
    status: "idle" as const,
    parentId: "deputy",
  };

  function teamOverview(input: {
    tasks?: ReadonlyArray<WorkspaceTask>;
    members?: ReadonlyArray<WorkspaceAgent>;
    onRemoveFromTeam?: (id: string) => void;
  }) {
    return (
      <>
        <ConfirmDialogHost />
        <TeamOverview
          group={teamGroup}
          agent={null}
          members={input.members ?? [deputy, reviewer]}
          leader={deputy}
          edges={[]}
          tasks={input.tasks ?? []}
          events={[]}
          messageLog={{}}
          projectTitle="Project"
          workspaceRoot="/workspace"
          providerOptions={[]}
          marketplaceItems={[]}
          inspectorTab="chat"
          inspectorAgent={deputy}
          onClose={() => {}}
          onSetInspectorTab={() => {}}
          onUpdateAgent={() => {}}
          onAddMessage={() => {}}
          onAddChild={() => {}}
          onRemoveFromTeam={input.onRemoveFromTeam ?? (() => {})}
          onDelete={() => {}}
          onPause={() => {}}
          onRun={() => {}}
        />
      </>
    );
  }

  it("offers Remove from team and confirms the workflow warning", async () => {
    const onRemoveFromTeam = vi.fn();
    await using screen = await render(teamOverview({ onRemoveFromTeam }));

    await userEvent.click(screen.getByRole("button", { name: "Actions for Reviewer" }));
    const item = screen.getByRole("menuitem", { name: /Remove from team/ });
    await userEvent.click(item);

    expect(document.body.textContent).toContain("Remove Reviewer from the team?");
    expect(document.body.textContent).toContain("standalone agent");
    expect(document.body.textContent).toContain("orphaned");

    screen
      .getByRole("button", { name: "Confirm" })
      .element()
      .dispatchEvent(new MouseEvent("click", { bubbles: true }));
    await vi.waitFor(() => expect(onRemoveFromTeam).toHaveBeenCalledWith("reviewer"));
    expect(onRemoveFromTeam).toHaveBeenCalledWith("reviewer");
  });

  it("disables the action and explains when the team has tasks", async () => {
    await using screen = await render(
      teamOverview({
        tasks: [
          {
            id: "task-1",
            agentId: "reviewer",
            title: "Ship it",
            status: "completed",
          } as WorkspaceTask,
        ],
      }),
    );

    await userEvent.click(screen.getByRole("button", { name: "Actions for Reviewer" }));
    expect(document.body.textContent).toContain(
      "The team is working. Stop it before removing members.",
    );
    expect(screen.getByRole("menuitem", { name: /Remove from team/ }).element()).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("protects the deputy with guidance", async () => {
    await using screen = await render(teamOverview({}));

    await userEvent.click(screen.getByRole("button", { name: "Actions for Coordinator" }));
    expect(document.body.textContent).toContain(
      "Assign the team leader or deputy role to another member first.",
    );
  });
});
