import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { AccessLevelPicker } from "./AccessLevelPicker";

it("shows the composer labels, team default, and reports explicit choices", async () => {
  const onChange = vi.fn();
  await using screen = await render(
    <div className="w-72">
      <AccessLevelPicker
        agent={{ executionMode: "supervised", followsTeamAccess: true }}
        group={{ defaultExecutionMode: "autonomous" }}
        onChange={onChange}
      />
    </div>,
  );

  const trigger = screen.getByRole("combobox", { name: "Access level" });
  await expect.element(trigger).toBeVisible();
  await expect.element(screen.getByText(/Team default \(Full access\)/)).toBeVisible();

  await userEvent.click(trigger);
  for (const label of ["Auto-accept edits", "Full access"]) {
    await expect.element(page.getByRole("option", { name: label })).toBeVisible();
  }
  await userEvent.click(page.getByRole("option", { name: "Auto-accept edits" }));
  expect(onChange).toHaveBeenCalledWith({ executionMode: "supervised", followsTeamAccess: false });
});

it("shows the resolved label when the member follows the team", async () => {
  await using screen = await render(
    <div className="w-72">
      <AccessLevelPicker
        agent={{ executionMode: "supervised", followsTeamAccess: false }}
        onChange={vi.fn()}
      />
    </div>,
  );
  await expect.element(screen.getByText("Auto-accept edits")).toBeVisible();
});
