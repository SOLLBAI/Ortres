import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { WorkflowDesignerDialog } from "./TeamDialogs";

it("gives the workflow a near full-screen shell that survives the Mermaid tab", async () => {
  await page.viewport(1366, 768);
  await using screen = await render(
    <WorkflowDesignerDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
      mermaid={<div data-testid="mermaid">mermaid</div>}
      checks={<div data-testid="checks">checks</div>}
    >
      <div data-testid="designer">canvas</div>
    </WorkflowDesignerDialog>,
  );

  const popup = document.querySelector('[data-slot="dialog-popup"]');
  expect(popup).not.toBeNull();
  const rect = popup!.getBoundingClientRect();
  // Near the whole viewport on a laptop, not the old 1152px-wide dialog.
  expect(rect.width).toBeGreaterThan(1366 * 0.9);
  expect(rect.height).toBeGreaterThan(768 * 0.88);

  expect(document.querySelector('[data-testid="designer"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="checks"]')).not.toBeNull();

  await userEvent.click(screen.getByRole("tab", { name: "Mermaid" }));
  expect(document.querySelector('[data-testid="mermaid"]')).not.toBeNull();
  expect(document.querySelector('[data-testid="designer"]')).toBeNull();
  expect(document.querySelector('[data-testid="checks"]')).not.toBeNull();
  expect(document.querySelector('[data-slot="dialog-popup"]')).toBe(popup);
});

it("takes the whole screen on a phone", async () => {
  await page.viewport(414, 896);
  await using _screen = await render(
    <WorkflowDesignerDialog
      open
      onOpenChange={() => {}}
      teamName="Development Team"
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
