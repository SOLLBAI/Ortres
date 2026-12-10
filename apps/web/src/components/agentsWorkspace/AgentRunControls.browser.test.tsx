import type { ServerProvider } from "@t3tools/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { AgentAccessMenu, AgentModelControls } from "./AgentRunControls";
import type { ProviderOption } from "./agentForm";
import { createAgent } from "./workspaceData";

const providerOptions: ReadonlyArray<ProviderOption> = [
  { id: "p1", label: "Codex", models: [{ slug: "gpt-5", name: "GPT-5" }] },
  { id: "p2", label: "Kilo", models: [{ slug: "kilo-1", name: "Kilo 1" }] },
];

function serverProvider(
  instanceId: string,
  displayName: string,
  model: { slug: string; name: string },
): ServerProvider {
  return {
    instanceId,
    driver: "codex",
    displayName,
    enabled: true,
    installed: true,
    status: "ready",
    auth: { status: "unauthenticated" },
    models: [
      {
        ...model,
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
}

const providers = [
  serverProvider("p1", "Codex", { slug: "gpt-5", name: "GPT-5" }),
  serverProvider("p2", "Kilo", { slug: "kilo-1", name: "Kilo 1" }),
];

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
    <div className="flex h-[520px] w-[760px] flex-col justify-end p-2.5">
      <div className="flex justify-end">
        <AgentModelControls
          agent={agent()}
          providers={providers}
          providerOptions={providerOptions}
          environmentId={null}
          workspaceCwd={null}
          modelLocked={false}
          onChange={onChange}
        />
      </div>
      <div className="mt-0.5 flex items-center gap-2">
        <AgentAccessMenu
          executionMode="manual"
          onChange={(executionMode) => onChange({ executionMode })}
        />
      </div>
    </div>,
  );

  await userEvent.click(page.getByRole("button", { name: "GPT-5" }));
  await userEvent.click(page.getByRole("button", { name: "Kilo" }));
  await userEvent.click(page.getByRole("option", { name: /Kilo 1/ }));
  expect(onChange).toHaveBeenCalledWith({
    providerInstanceId: "p2",
    providerLabel: "Kilo",
    model: "kilo-1",
    harness: "Kilo",
  });

  await userEvent.click(page.getByRole("button", { name: "Reasoning effort: High" }));
  await userEvent.click(page.getByRole("menuitemradio", { name: /Low/ }));
  expect(onChange).toHaveBeenCalledWith({ effort: "low" });

  await userEvent.click(page.getByRole("button", { name: "Access mode: Supervised" }));
  await userEvent.click(page.getByRole("menuitemradio", { name: /Full access/ }));
  expect(onChange).toHaveBeenCalledWith({ executionMode: "autonomous" });
  await expect.element(page.getByText("Applies from the next message.").last()).toBeVisible();
});

it("locks provider and model while the agent works", async () => {
  const onChange = vi.fn();
  await using _screen = await render(
    <AgentModelControls
      agent={agent()}
      providers={providers}
      providerOptions={providerOptions}
      environmentId={null}
      workspaceCwd={null}
      modelLocked
      onChange={onChange}
    />,
  );

  await expect.element(page.getByRole("button", { name: "GPT-5" })).toBeDisabled();
  // Effort stays changeable; only the provider and model are locked while it works.
  await expect.element(page.getByRole("button", { name: "Reasoning effort: High" })).toBeEnabled();
  await expect
    .element(page.getByText("Provider and model are locked while this agent works."))
    .toBeVisible();
  expect(onChange).not.toHaveBeenCalled();
});

it("disables the controls in a read-only team", async () => {
  const onChange = vi.fn();
  await using _screen = await render(
    <>
      <AgentModelControls
        agent={agent()}
        providers={providers}
        providerOptions={providerOptions}
        environmentId={null}
        workspaceCwd={null}
        modelLocked={false}
        disabled
        onChange={onChange}
      />
      <AgentAccessMenu executionMode="manual" disabled onChange={onChange} />
    </>,
  );

  await expect.element(page.getByRole("button", { name: "GPT-5" })).toBeDisabled();
  await expect
    .element(page.getByRole("button", { name: "Access mode: Supervised" }))
    .toBeDisabled();
});

it("truncates a long model name at a narrow width instead of wrapping", async () => {
  const narrowProviders = [
    serverProvider("p1", "Codex", {
      slug: "gpt-5",
      name: "A very long model name that cannot fit the composer",
    }),
  ];
  const screen = await render(
    <div className="w-80 p-2.5">
      <AgentModelControls
        agent={agent()}
        providers={narrowProviders}
        providerOptions={[{ id: "p1", label: "Codex", models: [] }]}
        environmentId={null}
        workspaceCwd={null}
        modelLocked={false}
        onChange={vi.fn()}
      />
    </div>,
  );

  const trigger = screen
    .getByRole("button", { name: /very long model name/i })
    .element() as HTMLElement;
  const label = trigger.querySelector<HTMLElement>("[data-chat-provider-model-picker-label]");
  const row = screen.container.querySelector<HTMLElement>("[data-agent-model-controls]");
  expect(label).not.toBeNull();
  expect(row).not.toBeNull();
  const labelStyle = getComputedStyle(label!);
  // One clipped, non-wrapping line: a long model name never pushes the row to a second line.
  expect(labelStyle.whiteSpace).toBe("nowrap");
  expect(labelStyle.overflowX).toBe("hidden");
  expect(getComputedStyle(row!).flexWrap).toBe("nowrap");
  expect(trigger.getBoundingClientRect().width).toBeLessThanOrEqual(176);
});
