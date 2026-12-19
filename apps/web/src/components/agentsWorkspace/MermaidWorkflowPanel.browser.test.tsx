import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { MermaidWorkflowPanel } from "./MermaidWorkflowPanel";
import { workflowToMermaid } from "./workflowMermaid";
import { seedWorkspace } from "./workspaceData";

it("says the code went into the draft and still needs Save after Apply", async () => {
  const state = seedWorkspace("project", "/repo");
  const group = state.groups[0]!;
  // No stored prompts, so only the two prompt lines below count.
  const members = state.agents
    .filter((agent) => agent.groupId === group.id)
    .map((agent) => ({ ...agent, instructions: "" }));
  const base = workflowToMermaid(members, []);
  // Prompt lines name a node by its Mermaid id.
  const [first, second] = [...base.matchAll(/^\s+(\w+)\[/gm)].map((match) => match[1]!);
  const code = `${base}\n  %% prompt ${first}: Own the plan.\n  %% prompt ${second}: Review the design.`;
  const onApply = vi.fn();
  await using screen = await render(
    <MermaidWorkflowPanel
      currentCode={code}
      members={members}
      onApply={onApply}
      checkState={state}
      checkGroupId={group.id}
      checkDeputyId={null}
      checkHarness={null}
    />,
  );

  await expect.element(screen.getByText(/Press Save to keep it/)).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Apply to workflow" }));

  expect(onApply).toHaveBeenCalledWith(code);
  await expect.element(screen.getByRole("button", { name: "Applied" })).toBeVisible();
  await expect
    .element(screen.getByRole("status"))
    .toHaveTextContent(
      "Applied to the workflow draft (2 prompts). Press Save to keep it, or Cancel to undo it.",
    );

  // Editing the code again means the draft no longer matches what is shown.
  await userEvent.type(screen.getByRole("textbox", { name: "Mermaid code" }), "\n");
  await expect.element(screen.getByRole("button", { name: "Apply to workflow" })).toBeVisible();
  await expect.element(screen.getByText(/Press Save to keep it/)).not.toBeInTheDocument();
});
