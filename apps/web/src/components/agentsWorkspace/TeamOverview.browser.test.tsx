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

function overview(onDissolveTeam: () => void) {
  return (
    <TeamOverview
      group={group}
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
