import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { WorkflowDesignerDialog, AddTeamMembersDialog } from "./TeamDialogs";
import { createAgent } from "./workspaceData";

it("gives the workflow a near-full-screen window that survives the Mermaid tab", async () => {
  await page.viewport(1366, 768);
  await using screen = await render(
    <WorkflowDesignerDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
      dirty={false}
      onSave={() => {}}
      onDiscard={() => {}}
      mermaid={<div data-testid="mermaid">mermaid</div>}
      checks={<div data-testid="checks">checks</div>}
    >
      <div data-testid="designer">canvas</div>
    </WorkflowDesignerDialog>,
  );

  const popup = document.querySelector('[data-slot="dialog-popup"]');
  expect(popup).not.toBeNull();
  const rect = popup!.getBoundingClientRect();
  // Most of the viewport, with only a small margin so the canvas gets the room.
  expect(rect.width).toBeGreaterThan(1366 * 0.9);
  expect(rect.width).toBeLessThan(1366);
  expect(rect.height).toBeGreaterThan(768 * 0.9);
  expect(rect.height).toBeLessThan(768);

  expect(document.querySelector('[data-testid="designer"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="checks"]')).not.toBeNull();

  await userEvent.click(screen.getByRole("tab", { name: "Mermaid" }));
  expect(document.querySelector('[data-testid="mermaid"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="designer"]')).toBeNull();
  expect(document.querySelector('[data-testid="checks"]')).not.toBeNull();
  expect(document.querySelector('[data-slot="dialog-popup"]')).toBe(popup);
});

it("caps the workflow window width on very wide screens", async () => {
  await page.viewport(1920, 1080);
  await using _screen = await render(
    <WorkflowDesignerDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
      dirty={false}
      onSave={() => {}}
      onDiscard={() => {}}
      mermaid={<div>mermaid</div>}
    >
      <div>canvas</div>
    </WorkflowDesignerDialog>,
  );

  const popup = document.querySelector('[data-slot="dialog-popup"]');
  expect(popup).not.toBeNull();
  const rect = popup!.getBoundingClientRect();
  expect(rect.width).toBeGreaterThanOrEqual(1790);
  expect(rect.width).toBeLessThanOrEqual(1800);
  expect(rect.height).toBeGreaterThan(1080 * 0.9);
  expect(rect.height).toBeLessThan(1080);
});

it("takes the whole screen on a phone", async () => {
  await page.viewport(414, 896);
  await using _screen = await render(
    <WorkflowDesignerDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
      dirty={false}
      onSave={() => {}}
      onDiscard={() => {}}
      mermaid={<div>mermaid</div>}
    >
      <div>canvas</div>
    </WorkflowDesignerDialog>,
  );

  const popup = document.querySelector('[data-slot="dialog-popup"]');
  expect(popup).not.toBeNull();
  const rect = popup!.getBoundingClientRect();
  expect(rect.width).toBeGreaterThanOrEqual(414);
  expect(rect.height).toBeGreaterThanOrEqual(896);
});

it("asks clearly before Cancel throws changes away, and offers Save when closed", async () => {
  await page.viewport(1366, 768);
  const onSave = vi.fn();
  const onDiscard = vi.fn();
  const onOpenChange = vi.fn();
  await using screen = await render(
    <WorkflowDesignerDialog
      open
      onOpenChange={onOpenChange}
      teamName="Development Team"
      dirty
      onSave={onSave}
      onDiscard={onDiscard}
      mermaid={<div>mermaid</div>}
    >
      <div>canvas</div>
    </WorkflowDesignerDialog>,
  );

  await expect.element(page.getByText("You have unsaved changes to the workflow.")).toBeVisible();

  // Cancel asks before discarding; Keep editing goes back to the designer.
  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await expect.element(page.getByText("Discard your workflow changes?")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Keep editing" }));
  await expect.element(page.getByText("Discard your workflow changes?")).not.toBeInTheDocument();
  expect(onDiscard).not.toHaveBeenCalled();

  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await userEvent.click(page.getByRole("button", { name: "Discard changes" }));
  expect(onDiscard).toHaveBeenCalledOnce();

  // Escape with unsaved changes asks Save or Discard instead of closing.
  await userEvent.keyboard("{Escape}");
  await expect.element(page.getByText("Save your workflow changes?")).toBeVisible();
  expect(onOpenChange).not.toHaveBeenCalledWith(false);
  await userEvent.click(page.getByRole("alertdialog").getByRole("button", { name: "Save" }));
  expect(onSave).toHaveBeenCalledOnce();
});

it("only offers standalone agents when adding members to a team that already exists", async () => {
  const onAdd = vi.fn();
  const standalone = createAgent({
    name: "Standalone Free",
    role: "QA Engineer",
    harness: "Codex",
  });
  await using _screen = await render(
    <AddTeamMembersDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
      agents={[
        standalone,
        createAgent({
          name: "Member Here",
          role: "QA Engineer",
          harness: "Codex",
          groupId: "team-here",
        }),
        createAgent({
          name: "Member Elsewhere",
          role: "QA Engineer",
          harness: "Codex",
          groupId: "team-elsewhere",
        }),
      ]}
      providerOptions={[
        { id: "codex", label: "Codex", models: [{ slug: "gpt-5", name: "GPT-5" }] },
      ]}
      onAdd={onAdd}
    />,
  );

  await expect.element(page.getByText("Standalone Free")).toBeVisible();
  await expect.element(page.getByText("Member Here")).not.toBeInTheDocument();
  await expect.element(page.getByText("Member Elsewhere")).not.toBeInTheDocument();

  await userEvent.click(page.getByText("Standalone Free"));
  await userEvent.click(page.getByRole("button", { name: "Add agent" }));
  expect(onAdd).toHaveBeenLastCalledWith([
    expect.objectContaining({ kind: "existing", agentId: standalone.id }),
  ]);
});

it("numbers a new harness member past the names the team already uses", async () => {
  await using _screen = await render(
    <AddTeamMembersDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
      agents={[]}
      takenNames={["Kilo Code 1", "Kilo Code 2", "Kilo Code 3"]}
      providerOptions={[
        { id: "kilo", label: "Kilo Code", models: [{ slug: "kilo-1", name: "Kilo 1" }] },
      ]}
      onAdd={() => {}}
    />,
  );

  await userEvent.click(page.getByRole("button", { name: "Add a new agent" }));
  await userEvent.click(page.getByRole("button", { name: "Add to team" }));

  await expect.element(page.getByText("Kilo Code 4")).toBeVisible();
  await expect.element(page.getByText("Kilo Code 1")).not.toBeInTheDocument();
});
