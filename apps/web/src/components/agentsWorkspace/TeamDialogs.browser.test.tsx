import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { WorkflowDesignerDialog } from "./TeamDialogs";

it("gives the workflow a large window that leaves the page around it and survives the Mermaid tab", async () => {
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
  // Large enough to draw in, but smaller than the screen so the page shows around it.
  expect(rect.width).toBeGreaterThan(1366 * 0.8);
  expect(rect.width).toBeLessThan(1366 * 0.9);
  expect(rect.height).toBeGreaterThan(768 * 0.7);
  expect(rect.height).toBeLessThan(768 * 0.85);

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
