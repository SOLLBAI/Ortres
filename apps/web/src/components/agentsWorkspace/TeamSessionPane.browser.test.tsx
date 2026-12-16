import { ProviderDriverKind, ProviderInstanceId, type ServerProvider } from "@ortres/contracts";
import type { ReactNode } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import type { AgentModelChange } from "./agentModelLock";
import { TeamSessionPane } from "./TeamSessionPane";

// The pane's own bar is under test; the session's timeline just shows where the composer goes.
vi.mock("~/state/entities", () => ({
  useServerConfigs: () => new Map(),
  useThreadProjection: () => ({ projection: { runtimeRequests: [], turnItems: [] } }),
  useThreadHistory: () => ({
    historyCursor: null,
    hasMoreHistory: false,
    loading: false,
    error: null,
    expanded: false,
    latestLocalTurnOrdinal: null,
  }),
  useThreadRunDetails: () => ({
    runs: [],
    messages: [],
    turnItems: [],
    thread: { worktreePath: null, branch: null },
  }),
}));
vi.mock("~/state/use-orchestration-command", () => ({ useOrchestrationCommand: () => () => {} }));

vi.mock("../chat/ReadOnlyThreadTimeline", () => ({
  ReadOnlyThreadTimeline: ({ children }: { children: () => ReactNode }) => children(),
}));

const provider: ServerProvider = {
  instanceId: ProviderInstanceId.make("kiloMain"),
  driver: ProviderDriverKind.make("claudeCode"),
  displayName: "Kilo",
  enabled: true,
  installed: true,
  version: null,
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [
    { slug: "sonnet/opus", name: "sonnet/opus", isCustom: false, capabilities: {} },
    { slug: "sonnet/haiku", name: "sonnet/haiku", isCustom: false, capabilities: {} },
  ],
  slashCommands: [],
  skills: [],
};

const providers = [provider];

const agent = {
  name: "Kilo Code 3",
  role: "Builder",
  color: "#5b8cff",
  providerInstanceId: "kiloMain",
  threadId: "t3",
  status: "idle" as const,
  providerLabel: "Kilo",
  model: "sonnet/opus",
};

it("stops a working member from its own session, like Stop in a chat", async () => {
  const onStop = vi.fn();
  await using screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      running={{ stopping: false, onStop }}
      providers={providers}
      modelLocked
      onModelChange={() => ({ changed: true })}
    />,
  );
  await userEvent.click(page.getByRole("button", { name: "Stop Kilo Code 3" }));
  expect(onStop).toHaveBeenCalledOnce();

  await screen.rerender(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      running={{ stopping: true, onStop }}
      providers={providers}
      modelLocked
      onModelChange={() => ({ changed: true })}
    />,
  );
  // A Stop that never ended the run can be pressed again to force it.
  await expect.element(page.getByText("Force stop")).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Stop Kilo Code 3" }));
  expect(onStop).toHaveBeenCalledTimes(2);

  await screen.rerender(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked
      onModelChange={() => ({ changed: true })}
    />,
  );
  await expect
    .element(page.getByRole("button", { name: "Stop Kilo Code 3" }))
    .not.toBeInTheDocument();
});

it("locks the model while the member works and says why", async () => {
  await using screen = await render(
    <TeamSessionPane
      agent={{ ...agent, status: "running" }}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked
      onModelChange={() => ({ changed: false, reason: "busy" }) as AgentModelChange}
    />,
  );
  await expect
    .element(page.getByText("Model can only be changed while this agent is idle."))
    .toBeVisible();
  await expect.element(page.getByRole("button", { name: "Model" })).toBeDisabled();

  // The same member idle again: the control is enabled without a reload.
  await screen.rerender(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked={false}
      onModelChange={() => ({ changed: true })}
    />,
  );
  await expect
    .element(page.getByText("Model can only be changed while this agent is idle."))
    .not.toBeInTheDocument();
  await expect.element(page.getByRole("button", { name: "Model" })).toBeEnabled();
});

it("opens the shared chat picker and saves the chosen model slug to that agent only", async () => {
  const onModelChange = vi.fn((): AgentModelChange => ({ changed: true }));
  await using _screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked={false}
      onModelChange={onModelChange}
    />,
  );
  await userEvent.click(page.getByRole("button", { name: "Model" }));
  // The chat page picker, not the old workspace combobox.
  expect(document.querySelector("[data-model-picker-content]")).not.toBeNull();
  await userEvent.click(page.getByRole("option", { name: /sonnet\/haiku/ }));
  expect(onModelChange).toHaveBeenCalledWith("sonnet/haiku");
});

it("keeps the previous model when the agent starts working mid-pick", async () => {
  await using _screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked={false}
      onModelChange={() => ({ changed: false, reason: "busy" }) as AgentModelChange}
    />,
  );
  // The mutation refuses the stale picker's save; the pane then shows the lock reason.
  await userEvent.click(page.getByRole("button", { name: "Model" }));
  await userEvent.click(page.getByRole("option", { name: /sonnet\/haiku/ }));
  await expect
    .element(page.getByText("Model can only be changed while this agent is idle."))
    .toBeVisible();
});

it("offers Retry and Change model beside a failed member's Failed badge", async () => {
  const onRetry = vi.fn();
  const onModelChange = vi.fn((): AgentModelChange => ({ changed: true }));
  await using _screen = await render(
    <TeamSessionPane
      agent={{ ...agent, status: "failed" }}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked={false}
      onModelChange={onModelChange}
      onRetry={onRetry}
    />,
  );

  await userEvent.click(page.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledOnce();

  await userEvent.click(page.getByRole("button", { name: "Change model" }));
  await userEvent.click(page.getByRole("option", { name: /sonnet\/haiku/ }));
  expect(onModelChange).toHaveBeenCalledWith("sonnet/haiku");
});

it("puts the model picker under the Team chat button, not in the header", async () => {
  await using _screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked={false}
      onModelChange={() => ({ changed: true })}
    />,
  );
  const teamChat = page.getByRole("button", { name: "Team chat" });
  const picker = page.getByRole("button", { name: "Model" });
  await expect.element(picker).toBeVisible();
  expect(picker.element().closest("[data-team-session-model-column]")).not.toBeNull();
  const teamChatBottom = teamChat.element().getBoundingClientRect().bottom;
  expect(picker.element().getBoundingClientRect().top).toBeGreaterThanOrEqual(teamChatBottom);
});
it("names a member's model by its short name, like the chat composer", async () => {
  const pathProvider: ServerProvider = {
    ...provider,
    models: [
      {
        slug: "11/deepseek/deepseek-v4.1-flash-1017-free",
        name: "Tokenrouter1/deepseek/deepseek-v4.1-flash-1017-free",
        shortName: "deepseek-v4.1-flash-1017-free",
        isCustom: false,
        capabilities: {},
      },
    ],
  };
  await using _screen = await render(
    <TeamSessionPane
      agent={{ ...agent, model: "11/deepseek/deepseek-v4.1-flash-1017-free" }}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={[pathProvider]}
      modelLocked={false}
      onModelChange={() => ({ changed: true })}
    />,
  );
  // Like the chat composer's chip: the short name, not the routed path.
  await expect
    .element(page.getByText("deepseek-v4.1-flash-1017-free", { exact: true }))
    .toBeVisible();
});

it("changes the member's access level from its session bar", async () => {
  const onChange = vi.fn();
  await using screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={providers}
      modelLocked={false}
      onModelChange={(): AgentModelChange => ({ changed: true })}
      access={{
        agent: { executionMode: "supervised" },
        group: null,
        disabled: false,
        onChange,
      }}
    />,
  );
  const chip = screen.getByRole("button", { name: "Permissions: Auto-accept edits" });
  await expect.element(chip).toBeVisible();
  // Under the read-only box with the model and thinking, not inside it with the status.
  expect(chip.element().closest("[data-team-session-access-column]")).not.toBeNull();
  expect(chip.element().closest("[data-team-session-status-column]")).toBeNull();
  await userEvent.click(chip);
  await userEvent.click(page.getByRole("menuitemradio", { name: "Full access" }));
  expect(onChange).toHaveBeenCalledWith({ executionMode: "autonomous", followsTeamAccess: false });
});

it("changes the member's thinking level next to the model chip", async () => {
  const effortProviders = [
    {
      instanceId: "p1",
      driver: "codex",
      displayName: "Codex",
      enabled: true,
      installed: true,
      status: "ready",
      models: [
        {
          slug: "sonnet/opus",
          name: "Opus",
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
                currentValue: "low",
              },
            ],
          },
        },
      ],
    } as unknown as ServerProvider,
  ];
  const onEffortChange = vi.fn();
  await using _screen = await render(
    <TeamSessionPane
      agent={{ ...agent, providerInstanceId: "p1", model: "sonnet/opus" }}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={effortProviders}
      modelLocked={false}
      onModelChange={(): AgentModelChange => ({ changed: true })}
      effort={{ value: "low", disabled: false, onChange: onEffortChange }}
    />,
  );
  const effort = page.getByRole("button", { name: "Reasoning effort: Low" });
  await expect.element(effort).toBeVisible();
  expect(effort.element().closest("[data-team-session-model-column]")).not.toBeNull();
  await userEvent.click(effort);
  await userEvent.click(page.getByRole("menuitemradio", { name: /High/ }));
  expect(onEffortChange).toHaveBeenCalledWith("high");
});

it("says when the member's model has no effort levels", async () => {
  await using _screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      providers={[]}
      modelLocked={false}
      onModelChange={(): AgentModelChange => ({ changed: true })}
      effort={{ value: undefined, disabled: false, onChange: () => {} }}
    />,
  );
  await expect.element(page.getByText("No effort levels", { exact: true })).toBeVisible();
  expect(page.getByRole("button", { name: /Reasoning effort/ }).elements()).toHaveLength(0);
});
