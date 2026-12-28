import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import { useState } from "react";

import "~/index.css";

import { render } from "../../../test/render";
import type { ProviderOption } from "./agentForm";
import { newHarnessMember } from "./teamDraft";
import { TeamMemberPicker } from "./TeamMemberPicker";
import type { TeamMemberEntry } from "./teamDraft";
import type { WorkspaceAgent } from "./types";
import { createAgent } from "./workspaceData";

const providerOptions: ReadonlyArray<ProviderOption> = [
  { id: "codex", label: "Codex", models: [{ slug: "gpt-5", name: "GPT-5" }] },
];

const agent = (name: string, groupId: string | null): WorkspaceAgent =>
  createAgent({ name, role: "QA Engineer", harness: "Codex", groupId });

const renderPicker = (agents: ReadonlyArray<WorkspaceAgent>, onChange = vi.fn()) =>
  render(
    <TeamMemberPicker
      agents={agents}
      providerOptions={providerOptions}
      members={[]}
      onChange={onChange}
    />,
  );

/** The picker is controlled: tick state only sticks when the parent keeps the members. */
function PickerHarness({ agents }: { agents: ReadonlyArray<WorkspaceAgent> }) {
  const [members, setMembers] = useState<ReadonlyArray<TeamMemberEntry>>([]);
  return (
    <TeamMemberPicker
      agents={agents}
      providerOptions={providerOptions}
      members={members}
      onChange={setMembers}
    />
  );
}

it("offers only standalone agents, never a member of any team", async () => {
  await using _screen = await render(
    <PickerHarness
      agents={[
        agent("Standalone Free", null),
        agent("Member Here", "team-here"),
        agent("Member Elsewhere", "team-elsewhere"),
      ]}
    />,
  );

  await expect.element(page.getByText("Standalone Free")).toBeVisible();
  await expect.element(page.getByText("Member Here")).not.toBeInTheDocument();
  await expect.element(page.getByText("Member Elsewhere")).not.toBeInTheDocument();

  // Ticking a standalone agent adds it to the draft; unticking removes it.
  const row = page.getByRole("checkbox", { name: /Standalone Free/ });
  await expect.element(row).not.toBeChecked();
  await userEvent.click(page.getByText("Standalone Free"));
  await expect.element(row).toBeChecked();
  await userEvent.click(page.getByText("Standalone Free"));
  await expect.element(row).not.toBeChecked();
});

it("narrows the standalone list with search without surfacing grouped agents", async () => {
  await using _screen = await renderPicker([
    agent("Atlas Free", null),
    agent("Zephyr Free", null),
    agent("Atlas Grouped", "team-here"),
  ]);

  await userEvent.type(page.getByPlaceholder("Search agents"), "Atlas");

  await expect.element(page.getByText("Atlas Free")).toBeVisible();
  await expect.element(page.getByText("Zephyr Free")).not.toBeInTheDocument();
  await expect.element(page.getByText("Atlas Grouped")).not.toBeInTheDocument();
});

it("asks for a harness when there are no agents at all", async () => {
  await using _screen = await renderPicker([]);

  await userEvent.click(page.getByRole("button", { name: "Add existing agents" }));

  await expect
    .element(page.getByText("You have no agents yet. Add a new agent instead."))
    .toBeVisible();
});

it("asks for a harness when every agent already belongs to a team", async () => {
  await using _screen = await renderPicker([
    agent("Member Here", "team-here"),
    agent("Member Elsewhere", "team-elsewhere"),
  ]);

  await userEvent.click(page.getByRole("button", { name: "Add existing agents" }));

  await expect
    .element(page.getByText("All your agents are already in a team. Add a new agent instead."))
    .toBeVisible();
});

it("still adds a harness member with a name", async () => {
  const onChange = vi.fn();
  await using _screen = await renderPicker([agent("Standalone Free", null)], onChange);

  await userEvent.click(page.getByRole("button", { name: "Add a new agent" }));
  await userEvent.type(page.getByPlaceholder("What the team calls it, e.g. Alex"), "Helper");
  await userEvent.click(page.getByRole("button", { name: "Add to team" }));

  expect(onChange).toHaveBeenLastCalledWith([
    expect.objectContaining({
      kind: "harness",
      name: "Helper",
      providerInstanceId: "codex",
      providerLabel: "Codex",
    }),
  ]);
});

it("suffixes a typed name that another picked member uses", async () => {
  const onChange = vi.fn();
  const alex = newHarnessMember({
    name: "Alex",
    providerInstanceId: "codex",
    providerLabel: "Codex",
    model: "gpt-5",
    index: 0,
  });
  await using _screen = await render(
    <TeamMemberPicker
      agents={[]}
      providerOptions={providerOptions}
      members={[alex]}
      onChange={onChange}
    />,
  );

  await userEvent.click(page.getByRole("button", { name: "Add a new agent" }));
  await userEvent.type(page.getByPlaceholder("What the team calls it, e.g. Alex"), "Alex");
  await userEvent.click(page.getByRole("button", { name: "Add to team" }));

  expect(onChange).toHaveBeenLastCalledWith([
    alex,
    expect.objectContaining({ kind: "harness", name: "Alex 2" }),
  ]);
});
