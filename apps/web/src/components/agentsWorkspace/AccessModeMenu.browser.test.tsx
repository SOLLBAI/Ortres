import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { AccessModeMenu } from "./AccessModeMenu";

it("sets the whole team's access mode and confirms full access", async () => {
  const onChange = vi.fn();
  await using _screen = await render(
    <AccessModeMenu
      scope="team"
      mode="mixed"
      selected="mixed"
      memberCount={3}
      onChange={onChange}
      running
    />,
  );

  await expect.element(page.getByText("Mixed")).toBeVisible();
  await expect.element(page.getByText("Applies after this turn")).toBeVisible();

  await userEvent.click(page.getByText("Mixed"));
  await userEvent.click(page.getByRole("menuitem", { name: /^Supervised/ }));
  expect(onChange).toHaveBeenCalledWith("manual");

  await userEvent.click(page.getByText("Mixed"));
  await userEvent.click(page.getByRole("menuitem", { name: /^Full access/ }));
  await expect.element(page.getByRole("alertdialog")).toBeVisible();
  await expect
    .element(
      page.getByText("All 3 members of this team can run commands and edit files without asking."),
    )
    .toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Allow full access" }));
  expect(onChange).toHaveBeenCalledWith("autonomous");
});

it("changes only one member and can return it to the team setting", async () => {
  const onChange = vi.fn();
  const onUseTeam = vi.fn();
  await using _screen = await render(
    <AccessModeMenu
      scope="member"
      mode="supervised"
      selected="team"
      teamMode="supervised"
      memberName="Kilo Code 8"
      onChange={onChange}
      onUseTeam={onUseTeam}
    />,
  );

  await expect.element(page.getByText("Team: Auto-accept edits")).toBeVisible();
  await expect.element(page.getByText("Applies after this turn")).not.toBeInTheDocument();

  await userEvent.click(page.getByText("Team: Auto-accept edits"));
  await userEvent.click(page.getByRole("menuitem", { name: "Use team setting" }));
  expect(onUseTeam).toHaveBeenCalledTimes(1);

  await userEvent.click(page.getByText("Team: Auto-accept edits"));
  await userEvent.click(page.getByRole("menuitem", { name: /^Full access/ }));
  await expect.element(page.getByRole("alertdialog")).toBeVisible();
  await expect
    .element(page.getByText("@Kilo Code 8 can run commands and edit files without asking."))
    .toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Allow full access" }));
  expect(onChange).toHaveBeenCalledWith("autonomous");
});
