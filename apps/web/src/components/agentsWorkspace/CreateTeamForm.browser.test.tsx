import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { Dialog, DialogPopup } from "../ui/dialog";
import { CreateTeamForm } from "./CreateTeamForm";
import { createAgent } from "./workspaceData";

const providerOptions = [
  { id: "codex-local", label: "Codex", models: [{ slug: "gpt-5", name: "GPT-5" }] },
];

function renderForm(agents: ReadonlyArray<ReturnType<typeof createAgent>>) {
  return render(
    <Dialog open>
      <DialogPopup>
        <CreateTeamForm
          agents={agents}
          providerOptions={providerOptions}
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
}

function isAfter(reference: Element, candidate: Element) {
  return (reference.compareDocumentPosition(candidate) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
}

it("keeps the add-member controls inside the Members section, after the list and before the deputy note", async () => {
  await page.viewport(720, 1100);
  const agents = [
    createAgent({ name: "Alice", role: "Engineer" }),
    createAgent({ name: "Bob", role: "Reviewer" }),
  ];
  await using _screen = await renderForm(agents);

  const emptyState = page
    .getByText("Add an existing agent or a harness below; one of them becomes your deputy.")
    .element();
  const membersSection = emptyState.closest("section");
  expect(membersSection).not.toBeNull();

  const addExisting = page.getByRole("button", { name: "Add existing agents" }).element();
  const addHarness = page.getByRole("button", { name: "Add a harness" }).element();
  const deputyNote = page.getByText(/The deputy is required:/).element();

  // The controls live inside Members, right after the list and before the deputy helper text.
  expect(membersSection!.contains(addExisting)).toBe(true);
  expect(membersSection!.contains(addHarness)).toBe(true);
  expect(isAfter(emptyState, addExisting)).toBe(true);
  expect(isAfter(addExisting, deputyNote)).toBe(true);

  // Ticking an agent adds its row above the controls without leaving the section.
  await userEvent.click(page.getByRole("checkbox", { name: /Alice/ }));
  const aliceRemove = page.getByRole("button", { name: "Remove Alice" }).element();
  expect(membersSection!.contains(aliceRemove)).toBe(true);
  expect(isAfter(aliceRemove, addExisting)).toBe(true);
  await expect.element(page.getByText("Deputy")).toBeVisible();
  expect(document.body.textContent).not.toContain("Add an existing agent or a harness below");
});

it("adds a harness with Enter and lists it above the add controls", async () => {
  await page.viewport(720, 1100);
  await using _screen = await renderForm([]);

  await userEvent.click(page.getByRole("button", { name: "Add a harness" }));
  await userEvent.fill(page.getByPlaceholder("What the team calls it, e.g. Alex"), "Alex");
  await userEvent.keyboard("{Enter}");

  const alexRow = page.getByText("Alex", { exact: true }).element();
  const addToTeam = page.getByRole("button", { name: "Add to team" }).element();
  expect(isAfter(alexRow, addToTeam)).toBe(true);
  await expect.element(page.getByText("Deputy")).toBeVisible();
  // The harness name clears so another member can be added.
  await expect.element(page.getByPlaceholder("What the team calls it, e.g. Alex")).toHaveValue("");
});
