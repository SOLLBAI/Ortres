import type { ServerProvider } from "@t3tools/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { AgentRunControls } from "./AgentRunControls";
import type { ProviderOption } from "./agentForm";
import { createAgent } from "./workspaceData";

const providerOptions: ReadonlyArray<ProviderOption> = [
  { id: "p1", label: "Codex", models: [{ slug: "gpt-5", name: "GPT-5" }] },
  { id: "p2", label: "Kilo", models: [{ slug: "kilo-1", name: "Kilo 1" }] },
];

const provider = {
  instanceId: "p1",
  driver: "codex",
  enabled: true,
  installed: true,
  status: "ready",
  models: [
    {
      slug: "gpt-5",
      name: "GPT-5",
      isCustom: false,
      capabilities: {
        optionDescriptors: [
          {
            id: "reasoningEffort",
            label: "Reasoning effort",
            type: "select",
            options: [
              { id: "low", label: "Low" },
              { id: "high", label: "High", isDefault: true },
            ],
            currentValue: "high",
          },
        ],
      },
    },
  ],
} as unknown as ServerProvider;

function agent(overrides: Partial<Parameters<typeof createAgent>[0]> = {}) {
  return createAgent({
    name: "Solo",
    providerInstanceId: "p1",
    providerLabel: "Codex",
    model: "gpt-5",
    effort: "high",
    ...overrides,
  });
}

it("changes provider, model, effort and access mode from the agent composer", async () => {
  const onChange = vi.fn();
  await using _screen = await render(
    <AgentRunControls
      agent={agent()}
      providers={[provider]}
      providerOptions={providerOptions}
      modelLocked={false}
      onChange={onChange}
    />,
  );

  await userEvent.click(page.getByRole("combobox", { name: "Provider" }));
  await userEvent.click(page.getByRole("option", { name: "Kilo" }));
  expect(onChange).toHaveBeenCalledWith({
    providerInstanceId: "p2",
    providerLabel: "Kilo",
    model: "",
    harness: "Kilo",
  });

  await userEvent.click(page.getByRole("combobox", { name: "Reasoning effort" }));
  await userEvent.click(page.getByRole("option", { name: "Low" }));
  expect(onChange).toHaveBeenCalledWith({ effort: "low" });

  await userEvent.click(page.getByRole("combobox", { name: "Access mode" }));
  await userEvent.click(page.getByRole("option", { name: "Full access" }));
  expect(onChange).toHaveBeenCalledWith({ executionMode: "autonomous" });
});

it("locks provider and model while the agent works", async () => {
  const onChange = vi.fn();
  await using _screen = await render(
    <AgentRunControls
      agent={agent()}
      providers={[provider]}
      providerOptions={providerOptions}
      modelLocked
      onChange={onChange}
    />,
  );

  await expect.element(page.getByRole("combobox", { name: "Provider" })).toBeDisabled();
  await expect.element(page.getByRole("combobox", { name: "Model" })).toBeDisabled();
  await expect
    .element(page.getByText("Provider and model are locked while this agent works."))
    .toBeVisible();
  expect(onChange).not.toHaveBeenCalled();
});
