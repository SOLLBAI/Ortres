import { ProviderDriverKind } from "@ortres/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { Dialog, DialogPopup } from "../ui/dialog";
import { CreateTeamForm } from "./CreateTeamForm";
import { createAgent } from "./workspaceData";

const providerOptions = [
  {
    id: "codex-local",
    label: "Codex",
    models: [{ slug: "gpt-5", name: "GPT-5" }],
    driverKind: ProviderDriverKind.make("codex"),
  },
];

function renderForm(
  agents: ReadonlyArray<ReturnType<typeof createAgent>>,
  onCreate = vi.fn(),
  teams: ReadonlyArray<{ id: string; name: string; deletedAt?: string }> = [],
) {
  return render(
    <Dialog open>
      <DialogPopup>
        <CreateTeamForm
          agents={agents}
          teams={teams}
          providerOptions={providerOptions}
          marketplaceItems={[]}
          parentId={null}
          initialName="Development Team"
          initialDescription=""
          initialColor="#6366f1"
          initialRoles={[]}
          onCancel={() => {}}
          onCreate={onCreate}
        />
      </DialogPopup>
    </Dialog>,
  );
}

function isAfter(reference: Element, candidate: Element) {
  return (reference.compareDocumentPosition(candidate) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
}

it("keeps the add-member controls inside the Members section, after the list and before the manager note", async () => {
  await page.viewport(720, 1100);
  const agents = [
    createAgent({ name: "Alice", role: "Engineer" }),
    createAgent({ name: "Bob", role: "Reviewer" }),
  ];
  await using _screen = await renderForm(agents);

  const emptyState = page
    .getByText("Add an existing agent or a new one below; one of them becomes your manager.")
    .element();
  const membersSection = emptyState.closest("section");
  expect(membersSection).not.toBeNull();

  const addExisting = page.getByRole("button", { name: "Add existing agents" }).element();
  const addHarness = page.getByRole("button", { name: "Add a new agent" }).element();
  const managerNote = page.getByText(/The manager gets your messages and hands the work/).element();

  // The controls live inside Members, right after the list and before the manager helper text.
  expect(membersSection!.contains(addExisting)).toBe(true);
  expect(membersSection!.contains(addHarness)).toBe(true);
  expect(isAfter(emptyState, addExisting)).toBe(true);
  expect(isAfter(addExisting, managerNote)).toBe(true);

  // Ticking an agent adds its row above the controls without leaving the section.
  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));
  const aliceRemove = page.getByRole("button", { name: "Remove Alice" }).element();
  expect(membersSection!.contains(aliceRemove)).toBe(true);
  expect(isAfter(aliceRemove, addExisting)).toBe(true);
  await expect.element(page.getByText("Manager")).toBeVisible();
  expect(document.body.textContent).not.toContain("Add an existing agent or a new one below");
});

it("shows the member's provider logo and model, not its role or stale harness label", async () => {
  await page.viewport(720, 1100);
  const cline = {
    ...createAgent({
      name: "Agent A Test",
      role: "Project Manager",
      providerInstanceId: "codex-local",
      model: "gpt-5",
    }),
    providerLabel: "Cline",
    harness: "ACP",
  };
  await using _screen = await renderForm([cline]);

  await userEvent.click(page.getByRole("checkbox", { name: /Agent A Test/ }));

  // The provider name lives on the logo's accessible label; the row shows the model.
  await expect.element(page.getByLabelText("Codex").first()).toBeVisible();
  await expect.element(page.getByText("GPT-5").first()).toBeVisible();
  await expect.element(page.getByText("Project Manager")).not.toBeInTheDocument();
  await expect.element(page.getByText(/ACP/)).not.toBeInTheDocument();
});

it("shows the harness and model chosen in an existing member's settings", async () => {
  await page.viewport(720, 1100);
  const options = [
    ...providerOptions,
    {
      id: "kilo-code",
      label: "Kilo Code",
      models: [{ slug: "deepseek-free", name: "DeepSeek Free" }],
      driverKind: ProviderDriverKind.make("kilo"),
    },
  ];
  const alice = createAgent({ name: "Alice", providerInstanceId: "codex-local", model: "gpt-5" });
  await using _screen = await render(
    <Dialog open>
      <DialogPopup>
        <CreateTeamForm
          agents={[alice]}
          providerOptions={options}
          marketplaceItems={[]}
          parentId={null}
          initialName="Development Team"
          initialDescription=""
          initialColor="#6366f1"
          initialRoles={[]}
          onCancel={() => {}}
          onCreate={vi.fn()}
        />
      </DialogPopup>
    </Dialog>,
  );

  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));
  await expect.element(page.getByText("GPT-5").first()).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Edit Alice" }));
  await userEvent.click(page.getByText("Model and access", { exact: true }));
  await userEvent.click(page.getByRole("combobox", { name: "Provider" }));
  await userEvent.click(page.getByRole("option", { name: "Kilo Code" }));
  await userEvent.click(page.getByRole("button", { name: "Save member" }));

  // The team is created on these settings, so the row must not keep showing the agent's own.
  const row = page.getByRole("button", { name: "Remove Alice" }).element().parentElement!;
  await expect.element(page.getByText("DeepSeek Free").first()).toBeVisible();
  expect(row.textContent).toContain("DeepSeek Free");
  expect(row.textContent).not.toContain("GPT-5");
  expect(row.querySelector('[aria-label="Kilo Code"]')).not.toBeNull();
});

it("adds a harness with Enter and lists it above the add controls", async () => {
  await page.viewport(720, 1100);
  await using _screen = await renderForm([]);

  await userEvent.click(page.getByRole("button", { name: "Add a new agent" }));
  await userEvent.fill(page.getByPlaceholder("What the team calls it, e.g. Alex"), "Alex");
  await userEvent.keyboard("{Enter}");

  const alexRow = page.getByText("Alex", { exact: true }).element();
  const addToTeam = page.getByRole("button", { name: "Add to team" }).element();
  expect(isAfter(alexRow, addToTeam)).toBe(true);
  await expect.element(page.getByText("Manager")).toBeVisible();
  // The harness name clears so another member can be added.
  await expect.element(page.getByPlaceholder("What the team calls it, e.g. Alex")).toHaveValue("");
});

it("keeps advanced manager settings collapsed with a one-line summary", async () => {
  await page.viewport(720, 1100);
  await using _screen = await renderForm([]);

  await expect.element(page.getByText("Advanced settings")).toBeVisible();
  await expect.element(page.getByText(/The recommended settings work/)).toBeVisible();
  await expect.element(page.getByText("Decisions")).not.toBeInTheDocument();
  await expect.element(page.getByText("What the manager always does")).not.toBeInTheDocument();

  await userEvent.click(page.getByRole("button", { name: /Advanced settings/ }));
  await expect.element(page.getByText("Decisions")).toBeVisible();
  await expect.element(page.getByText("What the manager always does")).toBeVisible();
  await expect
    .element(page.getByText("Each member works in its own copy of the project"))
    .toBeVisible();
});

it("reads one AI member, not one AI members, for a team with a single member", async () => {
  await page.viewport(720, 1100);
  const alice = createAgent({ name: "Alice", role: "Engineer" });
  await using _screen = await renderForm([alice]);

  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));

  await expect
    .element(page.getByText("1 AI member · you lead, Alice is the manager."))
    .toBeVisible();
  await expect.element(page.getByText(/1 AI members/)).not.toBeInTheDocument();
});

it("edits a member's role, description and instructions before creating the team", async () => {
  await page.viewport(720, 1100);
  const alice = createAgent({ name: "Alice", role: "Engineer" });
  const onCreate = vi.fn();
  await using _screen = await renderForm([alice], onCreate);

  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));
  await userEvent.click(page.getByRole("button", { name: "Edit Alice" }));

  await userEvent.click(page.getByText("Behaviour", { exact: true }));
  await userEvent.fill(
    page.getByPlaceholder("e.g. Backend developer, Code reviewer, Content writer"),
    "Architect",
  );
  await userEvent.fill(
    page.getByPlaceholder("What this member handles, so teammates know when to ask it."),
    "Owns the data model.",
  );
  await userEvent.type(
    page.getByPlaceholder("How this member should do its work."),
    "Prefer small migrations.",
  );
  await userEvent.click(page.getByRole("button", { name: "Save member" }));

  // The row shows the model, not the role; the saved role is checked at creation below.
  await userEvent.click(page.getByRole("button", { name: "Create team" }));
  const team = onCreate.mock.calls[0]?.[0] as {
    agents: ReadonlyArray<{
      name: string;
      role: string;
      description?: string;
      instructions: string;
    }>;
  };
  const member = team.agents.find((agent) => agent.name === "Alice");
  expect(member?.role).toBe("Architect");
  expect(member?.description).toBe("Owns the data model.");
  expect(member?.instructions).toBe("Prefer small migrations.");
});

it("shows no stray newline and one avatar preview in the edit dialog", async () => {
  await page.viewport(720, 1100);
  const alice = createAgent({ name: "Alice", role: "Engineer" });
  await using _screen = await renderForm([alice]);

  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));
  await userEvent.click(page.getByRole("button", { name: "Edit Alice" }));

  const dialog = page.getByRole("dialog", { name: "Edit Alice" });
  await expect.element(dialog).toBeVisible();
  expect(dialog.element().textContent).not.toContain("\\n");
  // Only the avatar picker previews the member; the emoji buttons are size-7.
  expect(dialog.element().querySelectorAll(".size-11")).toHaveLength(1);
});

it("shows a member's model as the picker does and keeps a long model name inside its column", async () => {
  await page.viewport(720, 1100);
  // From the app: Kilo's free model is stored as "11/deepseek/…" and the picker names it
  // "Tokenrouter1/deepseek/…"; the member line showed the slug and the name ran out of its box.
  const longName = "Tokenrouter1/deepseek/deepseek-v4.1-flash-1017-free-with-a-very-long-suffix";
  const kilo = [
    {
      id: "kilo-code",
      label: "Kilo Code",
      models: [{ slug: "11/deepseek/deepseek-v4.1-flash-1017-free", name: longName }],
    },
  ];
  await using _screen = await render(
    <Dialog open>
      <DialogPopup>
        <CreateTeamForm
          agents={[]}
          providerOptions={kilo}
          marketplaceItems={[]}
          parentId={null}
          initialName="Development Team"
          initialDescription=""
          initialColor="#6366f1"
          initialRoles={[]}
          onCancel={() => {}}
          onCreate={vi.fn()}
        />
      </DialogPopup>
    </Dialog>,
  );

  await userEvent.click(page.getByRole("button", { name: "Add a new agent" }));
  const trigger = page.getByText(longName).element().closest("button") as HTMLElement;
  // The harness and model columns share the box evenly; a long name must not widen its own.
  const box = trigger.closest("label")!.parentElement!.getBoundingClientRect();
  const width = trigger.getBoundingClientRect().width;
  expect(width).toBeLessThan(box.width * 0.6);

  await userEvent.fill(page.getByPlaceholder("What the team calls it, e.g. Alex"), "Alex");
  await userEvent.keyboard("{Enter}");
  // The row names the model once, shortened after the routing prefix, with no provider text.
  await expect
    .element(page.getByText("deepseek-v4.1-flash-1017-free-with-a-very-long-suffix"))
    .toBeVisible();
  expect(document.body.textContent).not.toContain("Kilo Code · ");
  expect(document.body.textContent).not.toContain("11/deepseek");
});

it("refuses a name a deleted team still holds in its undo window", async () => {
  await page.viewport(720, 1100);
  await using _screen = await renderForm([], vi.fn(), [
    { id: "deleted-team", name: "Development Team", deletedAt: "2999-01-01T00:00:00.000Z" },
  ]);

  await expect
    .element(
      page
        .getByText(
          "A deleted team still waiting for undo uses this name. Undo it, or pick another name.",
        )
        .first(),
    )
    .toBeVisible();
  await expect.element(page.getByRole("button", { name: "Create team" })).toBeDisabled();

  await userEvent.fill(page.getByPlaceholder("e.g. Development Team"), "Platform Team");
  await expect
    .element(
      page
        .getByText(
          "A deleted team still waiting for undo uses this name. Undo it, or pick another name.",
        )
        .first(),
    )
    .not.toBeInTheDocument();
});

it("fills the form from a template, keeps the user's own members, and can go back to empty", async () => {
  await page.viewport(720, 1100);
  const alice = createAgent({ name: "Alice" });
  const onCreate = vi.fn();
  await using _screen = await render(
    <Dialog open>
      <DialogPopup>
        <CreateTeamForm
          agents={[alice]}
          providerOptions={providerOptions}
          marketplaceItems={[]}
          parentId={null}
          initialName=""
          initialDescription=""
          initialColor="#6366f1"
          initialRoles={[]}
          onCancel={() => {}}
          onCreate={onCreate}
        />
      </DialogPopup>
    </Dialog>,
  );

  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));
  await userEvent.click(page.getByRole("button", { name: "Build team" }));
  await userEvent.click(page.getByRole("button", { name: "Review team" }));
  await expect.element(page.getByText("Tester", { exact: true })).toBeVisible();
  await expect.element(page.getByText("Builder", { exact: true })).not.toBeInTheDocument();

  await userEvent.click(page.getByRole("button", { name: "Create team" }));
  const team = onCreate.mock.calls[0]?.[0] as {
    group: { name: string };
    agents: ReadonlyArray<{ name: string; role: string; providerInstanceId: string }>;
  };
  expect(team.group.name).toBe("Review team");
  expect(team.agents.map((agent) => [agent.name, agent.role])).toEqual([
    ["Coordinator", "Manager"],
    ["Reviewer", "Checks the work"],
    ["Tester", "Tries it out"],
    ["Alice", expect.any(String)],
  ]);
  expect(team.agents.slice(0, 3).every((agent) => agent.providerInstanceId === "codex-local")).toBe(
    true,
  );

  await userEvent.click(page.getByRole("button", { name: "Empty team" }));
  await expect.element(page.getByText("Tester", { exact: true })).not.toBeInTheDocument();
  await expect.element(page.getByRole("button", { name: "Remove Alice" })).toBeVisible();
});
