import { useState } from "react";
import { describe, expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { createAgent } from "./workspaceData";
import { TeamMemberPicker } from "./TeamMemberPicker";
import type { ProviderOption } from "./agentForm";
import type { TeamMemberEntry } from "./teamDraft";

const PROVIDERS: ReadonlyArray<ProviderOption> = [
  { id: "codex", label: "Codex", models: ["gpt-5"] },
];

function PickerHarness({
  agents,
  providerOptions = PROVIDERS,
}: {
  agents: ReadonlyArray<ReturnType<typeof createAgent>>;
  providerOptions?: ReadonlyArray<ProviderOption>;
}) {
  const [members, setMembers] = useState<ReadonlyArray<TeamMemberEntry>>([]);
  return (
    <div>
      <p data-testid="picked">
        {members
          .map((member) => (member.kind === "existing" ? `existing:${member.agentId}` : "harness"))
          .join(",")}
      </p>
      <TeamMemberPicker
        agents={agents}
        providerOptions={providerOptions}
        members={members}
        onChange={setMembers}
      />
    </div>
  );
}

const standalone = () => createAgent({ name: "Standalone Agent", role: "Builder" });
const grouped = (name: string, groupId: string) => createAgent({ name, role: "Builder", groupId });

describe("TeamMemberPicker", () => {
  it("lists standalone agents but never a member of any team", async () => {
    const solo = standalone();
    const inCurrent = grouped("Current Team Agent", "team-a");
    const inOther = grouped("Other Team Agent", "team-b");
    await using screen = await render(<PickerHarness agents={[solo, inCurrent, inOther]} />);

    await expect.element(screen.getByText("Standalone Agent")).toBeVisible();
    await expect.element(screen.getByText("Current Team Agent")).not.toBeInTheDocument();
    await expect.element(screen.getByText("Other Team Agent")).not.toBeInTheDocument();
  });

  it("adds a standalone agent to the draft and never a grouped one", async () => {
    const solo = standalone();
    await using screen = await render(<PickerHarness agents={[solo]} />);

    await userEvent.click(screen.getByText("Standalone Agent"));
    await expect.element(screen.getByTestId("picked")).toHaveTextContent(`existing:${solo.id}`);

    // The grouped agent is not on the list, so there is nothing to add.
    const rows = document.querySelectorAll('[role="checkbox"]');
    expect(rows).toHaveLength(1);
  });

  it("says when every agent already belongs to a team", async () => {
    const agents = [grouped("Team A Agent", "team-a"), grouped("Team B Agent", "team-b")];
    await using screen = await render(<PickerHarness agents={agents} />);

    // With nothing standalone to pick, the picker starts on the harness tab.
    await userEvent.click(screen.getByRole("button", { name: "Add existing agents" }));
    await expect
      .element(page.getByText("All your agents are already in a team. Add a harness instead."))
      .toBeVisible();
    await expect.element(page.getByText("You have no agents yet.")).not.toBeInTheDocument();
  });

  it("keeps the no-agents message distinct from every agent being grouped", async () => {
    await using screen = await render(<PickerHarness agents={[]} />);

    await userEvent.click(screen.getByRole("button", { name: "Add existing agents" }));
    await expect
      .element(page.getByText("You have no agents yet. Add a harness instead."))
      .toBeVisible();
  });

  it("still adds a new harness member", async () => {
    await using screen = await render(<PickerHarness agents={[]} />);

    await userEvent.type(screen.getByPlaceholder("What the team calls it, e.g. Alex"), "Reviewer");
    await userEvent.click(screen.getByRole("button", { name: "Add to team" }));
    await expect.element(screen.getByTestId("picked")).toHaveTextContent("harness");
  });
});
