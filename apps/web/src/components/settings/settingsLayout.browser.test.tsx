import { expect, it } from "vite-plus/test";

import { render } from "../../../test/render";
import { SettingsSection } from "./settingsLayout";

it("folds and unfolds a collapsible section from its title", async () => {
  await using screen = await render(
    <SettingsSection id="skills" title="Skills" collapsible>
      <p>A skill row</p>
    </SettingsSection>,
  );
  const toggle = screen.getByRole("button", { name: "Skills" });

  await expect.element(toggle).toHaveAttribute("aria-expanded", "true");
  await expect.element(screen.getByText("A skill row")).toBeVisible();

  await toggle.click();
  await expect.element(toggle).toHaveAttribute("aria-expanded", "false");
  await expect.element(screen.getByText("A skill row")).not.toBeInTheDocument();

  await toggle.click();
  await expect.element(screen.getByText("A skill row")).toBeVisible();
});

it("keeps a plain section's title as text", async () => {
  await using screen = await render(
    <SettingsSection title="MCP servers">
      <p>A server row</p>
    </SettingsSection>,
  );

  await expect.element(screen.getByRole("heading", { name: "MCP servers" })).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "MCP servers" })).not.toBeInTheDocument();
});
