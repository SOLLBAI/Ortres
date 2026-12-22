import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { AddTeamMembers } from "./AddTeamMembers";
import { createAgent } from "./workspaceData";

it("only offers standalone agents when adding members to a team that already exists", async () => {
  const onAdd = vi.fn();
  const standalone = createAgent({
    name: "Standalone Free",
    role: "QA Engineer",
    harness: "Codex",
  });
  await using _screen = await render(
    <AddTeamMembers
      onClose={() => {}}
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

it("points to creating an agent when none is free to join", async () => {
  const onCreateNew = vi.fn();
  await using screen = await render(
    <AddTeamMembers
      onClose={() => {}}
      agents={[createAgent({ name: "Taken", groupId: "team-here" })]}
      providerOptions={[]}
      onAdd={() => {}}
      onCreateNew={onCreateNew}
    />,
  );

  await expect
    .element(screen.getByText("No agent is free to join. Create a new one below."))
    .toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Add agent" })).toBeDisabled();
  await userEvent.click(screen.getByRole("button", { name: "Create new agent" }));
  expect(onCreateNew).toHaveBeenCalledOnce();
});
