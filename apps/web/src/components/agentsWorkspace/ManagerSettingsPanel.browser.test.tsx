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
  await expect.element(page.getByText("What the manager always does")).toBeVisible();
  await expect
    .element(page.getByText("Never claims to have handed out work it did not send."))
    .not.toBeVisible();
  await userEvent.click(page.getByText("What the manager always does"));
  await expect
    .element(page.getByText("Never claims to have handed out work it did not send."))
    .toBeVisible();
  await expect
    .element(page.getByRole("radiogroup", { name: "Times work is passed on" }))
    .not.toBeInTheDocument();
  await userEvent.click(page.getByText("Pace", { exact: true }));
  await expect
    .element(page.getByRole("radio", { name: "Up to 6" }))
    .toHaveAttribute("aria-checked", "true");
  await expect
    .element(page.getByRole("radiogroup", { name: "Times work is passed on" }))
    .toBeVisible();

  await userEvent.click(page.getByRole("radio", { name: "Up to 3" }));
  expect(onChange).toHaveBeenLastCalledWith({ handoffLimit: 3 });
  await userEvent.click(page.getByText("When a member stops", { exact: true }));
  await userEvent.click(page.getByRole("switch", { name: /^Take over when a member stops/ }));
  expect(onChange).toHaveBeenLastCalledWith({ takeOverStopped: false });
  await userEvent.click(page.getByRole("button", { name: /^Ask me first/ }));
  expect(onChange).toHaveBeenLastCalledWith({ decidePolicy: "ask", requireApproval: true });
});

it("lets the team choose how a stopped member is got going again", async () => {
  await page.viewport(520, 1100);
  const onChange = vi.fn();
  await using _screen = await render(
    <div className="p-4">
      <ManagerSettingsPanel
        value={{
          ...MANAGER_DEFAULTS,
          backupModels: [{ instanceId: "codex", label: "Codex", model: "gpt-5" }],
        }}
        onChange={onChange}
        providers={[
          {
            id: "codex",
            label: "Codex",
            models: [
              { slug: "gpt-5", name: "gpt-5", isCustom: false },
              { slug: "gpt-5-mini", name: "gpt-5-mini", isCustom: false },
            ],
          },
          {
            id: "kilo",
            label: "Kilo",
            models: [{ slug: "sonnet", name: "sonnet", isCustom: false }],
          },
        ]}
      />
    </div>,
  );
  await userEvent.click(page.getByText("When a member stops", { exact: true }));
  await expect
    .element(page.getByRole("radio", { name: "Once", exact: true }))
    .toHaveAttribute("aria-checked", "true");
  await expect.element(page.getByText("Codex · gpt-5", { exact: true })).toBeVisible();

  await userEvent.click(page.getByRole("radio", { name: "2 times", exact: true }));
  expect(onChange).toHaveBeenLastCalledWith({ retryStopped: 2 });
  await userEvent.click(page.getByRole("combobox", { name: "Add a backup model" }));
  await userEvent.fill(page.getByPlaceholder("Search models"), "sonnet");
  await expect.element(page.getByRole("option", { name: "Kilo · sonnet" })).toBeVisible();
  await expect
    .element(page.getByRole("option", { name: "Codex · gpt-5-mini" }))
    .not.toBeInTheDocument();
  await userEvent.click(page.getByRole("option", { name: "Kilo · sonnet" }));
  expect(onChange).toHaveBeenLastCalledWith({
    backupModels: [
      { instanceId: "codex", label: "Codex", model: "gpt-5" },
      { instanceId: "kilo", label: "Kilo", model: "sonnet" },
    ],
  });
  await userEvent.click(page.getByRole("button", { name: "Remove gpt-5" }));
  expect(onChange).toHaveBeenLastCalledWith({ backupModels: [] });
});

it("leaves member worktrees off until turned on", async () => {
  const onChange = vi.fn();
  await using _screen = await render(
    <ManagerSettingsPanel value={MANAGER_DEFAULTS} onChange={onChange} providers={[]} />,
  );
  const toggle = page.getByRole("switch", {
    name: /Each member works in its own copy of the project/,
  });
  await expect.element(toggle).not.toBeChecked();
  await userEvent.click(toggle);
  expect(onChange).toHaveBeenLastCalledWith({ memberWorktrees: true });
});
