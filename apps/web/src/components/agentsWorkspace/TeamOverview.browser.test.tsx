import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { TeamOverview } from "./TeamOverview";
import type { WorkspaceGroup } from "./types";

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

describe("deputy questions", () => {
  const userLed: WorkspaceGroup = { ...group, ownerIsUser: true, decidePolicy: "decide" };

  it("changes how much the deputy decides after the team exists", async () => {
    const onUpdateGroup = vi.fn();
    await using screen = await render(overview(() => {}, onUpdateGroup, userLed));

    await expect
      .element(screen.getByRole("button", { name: /Decide and report/ }))
      .toHaveAttribute("aria-pressed", "true");
    await userEvent.click(screen.getByRole("button", { name: /Ask me first/ }));

    expect(onUpdateGroup).toHaveBeenCalledWith("team-1", { decidePolicy: "ask" });
  });

  it("is not offered for a team without a user leader", async () => {
    await using screen = await render(overview(() => {}, vi.fn()));

    expect(screen.container.textContent).not.toContain("Decide and report");
  });
});
