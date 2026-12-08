import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { AgentLanding } from "./AgentLanding";

function landing(overrides: {
  hasItems: boolean;
  onCreateAgent?: () => void;
  onCreateTeam?: () => void;
  onBrowse?: () => void;
  readOnly?: boolean;
}) {
  return (
    <AgentLanding
      hasItems={overrides.hasItems}
      onCreateAgent={overrides.onCreateAgent ?? (() => {})}
      onCreateTeam={overrides.onCreateTeam ?? (() => {})}
      onBrowse={overrides.onBrowse ?? (() => {})}
      readOnly={overrides.readOnly}
    />
  );
}

it("is titled Create your agent and leads with creating an agent", async () => {
  const onCreateAgent = vi.fn();
  const onCreateTeam = vi.fn();
  const onBrowse = vi.fn();
  await using screen = await render(
    landing({ hasItems: false, onCreateAgent, onCreateTeam, onBrowse }),
  );

  await expect.element(screen.getByRole("heading", { name: "Create your agent" })).toBeVisible();
  expect(screen.container.textContent).not.toContain("No agents yet");
  expect(screen.container.textContent).toContain("Start with one agent");

  await userEvent.click(screen.getByRole("button", { name: "Create your agent" }));
  expect(onCreateAgent).toHaveBeenCalledTimes(1);
  await userEvent.click(screen.getByRole("button", { name: "Create a team" }));
  expect(onCreateTeam).toHaveBeenCalledTimes(1);
  await userEvent.click(screen.getByRole("button", { name: "Browse templates" }));
  expect(onBrowse).toHaveBeenCalledTimes(1);
});

it("does not claim the workspace is empty when items exist", async () => {
  await using screen = await render(landing({ hasItems: true }));

  await expect.element(screen.getByRole("heading", { name: "Create your agent" })).toBeVisible();
  expect(screen.container.textContent).toContain("No conversation is selected");
  expect(screen.container.textContent).not.toContain("Start with one agent");
});

it("disables every create action in a read-only session", async () => {
  const onCreateAgent = vi.fn();
  const onCreateTeam = vi.fn();
  const onBrowse = vi.fn();
  await using screen = await render(
    landing({ hasItems: false, onCreateAgent, onCreateTeam, onBrowse, readOnly: true }),
  );

  const agent = screen.getByRole("button", { name: "Create your agent" });
  const team = screen.getByRole("button", { name: "Create a team" });
  const browse = screen.getByRole("button", { name: "Browse templates" });
  await expect.element(agent).toBeDisabled();
  await expect.element(team).toBeDisabled();
  await expect.element(browse).toBeDisabled();
  expect(onCreateAgent).not.toHaveBeenCalled();
  expect(onCreateTeam).not.toHaveBeenCalled();
  expect(onBrowse).not.toHaveBeenCalled();
});
