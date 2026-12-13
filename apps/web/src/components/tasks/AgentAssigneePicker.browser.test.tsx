import "~/index.css";
import { useState } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { AgentAssigneePicker } from "./AgentAssigneePicker";

const AGENTS = [
  { id: "agent-1", name: "Kilo Code 1", role: "Manager", teamName: "Development Team" },
  { id: "agent-2", name: "OpenCode 1", role: "Member", teamName: null },
];

it("lists and searches the project's agents", async () => {
  const onChange = vi.fn();
  await using screen = await render(
    <AgentAssigneePicker agents={AGENTS} value="" onChange={onChange} ariaLabel="Assigned agent" />,
  );

  const trigger = screen.getByRole("combobox", { name: /Assigned agent/ });
  (trigger.element() as HTMLElement).focus();
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByRole("option", { name: /Kilo Code 1/ })).toBeVisible();
  await expect.element(page.getByRole("option", { name: /OpenCode 1/ })).toBeVisible();

  await userEvent.fill(page.getByPlaceholder("Search agents"), "opencode");
  await expect.element(page.getByRole("option", { name: /Kilo Code 1/ })).not.toBeInTheDocument();
  await userEvent.click(page.getByRole("option", { name: /OpenCode 1/ }));
  expect(onChange).toHaveBeenCalledWith("OpenCode 1");
});

it("keeps free text behind an explicit custom label action", async () => {
  function Wrapper() {
    const [value, setValue] = useState("");
    return (
      <AgentAssigneePicker
        agents={AGENTS}
        value={value}
        onChange={setValue}
        ariaLabel="Assigned agent"
      />
    );
  }
  await using screen = await render(<Wrapper />);

  const trigger = screen.getByRole("combobox", { name: /Assigned agent/ });
  (trigger.element() as HTMLElement).focus();
  await userEvent.keyboard("{Enter}");
  await userEvent.click(page.getByRole("button", { name: "Use a custom label" }));

  const input = screen.getByRole("textbox", { name: "Assigned agent" });
  await expect.element(input).toBeVisible();
  await userEvent.type(input, "Custom Bot");
  await expect.element(input).toHaveValue("Custom Bot");

  await userEvent.click(screen.getByRole("button", { name: "Choose from project agents" }));
  await expect.element(screen.getByRole("combobox", { name: /Assigned agent/ })).toBeVisible();
});
