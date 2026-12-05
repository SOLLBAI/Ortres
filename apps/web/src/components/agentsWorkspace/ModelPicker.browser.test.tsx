import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import type { AgentModelOption } from "./agentForm";
import { ModelPicker } from "./ModelPicker";

const models: ReadonlyArray<AgentModelOption> = [
  {
    slug: "1/deepseek/deepseek-v4.1-flash",
    name: "tokenrouter/deepseek/deepseek-v4.1-flash",
    shortName: "DeepSeek V4.1 Flash",
    subProvider: "tokenrouter",
    isCustom: false,
  },
  {
    slug: "1/claude/claude-opus-4",
    name: "tokenrouter/claude/claude-opus-4",
    shortName: "Claude Opus 4",
    subProvider: "tokenrouter",
    isCustom: false,
  },
];

it("shows friendly labels while handing back the stored slug", async () => {
  const onChange = vi.fn();
  await using screen = await render(
    <ModelPicker models={models} value="1/deepseek/deepseek-v4.1-flash" onChange={onChange} />,
  );

  const trigger = screen.getByRole("combobox");
  await expect.element(trigger).toBeVisible();
  await userEvent.click(trigger);

  await userEvent.fill(screen.getByPlaceholder("Search models"), "tokenrouter");
  await expect.element(screen.getByRole("option", { name: /claude\/claude-opus-4/ })).toBeVisible();

  await userEvent.click(screen.getByRole("option", { name: /claude\/claude-opus-4/ }));
  expect(onChange).toHaveBeenLastCalledWith("1/claude/claude-opus-4");
});
