import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";

import { render } from "../../../test/render";

import { ManagerSettingsPanel } from "./ManagerSettingsPanel";
import { MANAGER_DEFAULTS } from "./managerPackage";

it("shows the manager's built-in rules and lets the team change its settings", async () => {
  await page.viewport(520, 900);
  const onChange = vi.fn();
  await using _screen = await render(
    <div className="p-4">
      <ManagerSettingsPanel value={MANAGER_DEFAULTS} onChange={onChange} />
    </div>,
  );
  await expect.element(page.getByText("Built in")).toBeVisible();
  await expect
    .element(page.getByText("Never claims to have handed out work it did not send."))
    .toBeVisible();
  await expect
    .element(page.getByRole("radio", { name: "Up to 6" }))
    .toHaveAttribute("aria-checked", "true");

  await userEvent.click(page.getByRole("radio", { name: "Up to 3" }));
  expect(onChange).toHaveBeenLastCalledWith({ handoffLimit: 3 });
  await userEvent.click(page.getByRole("switch"));
  expect(onChange).toHaveBeenLastCalledWith({ takeOverStopped: false });
});
