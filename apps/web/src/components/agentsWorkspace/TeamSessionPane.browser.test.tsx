import type { ReactNode } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { TeamSessionPane } from "./TeamSessionPane";

// The pane's own bar is under test; the session's timeline just shows where the composer goes.
vi.mock("~/state/entities", () => ({
  useThreadProjection: () => ({ projection: { runtimeRequests: [], turnItems: [] } }),
}));
vi.mock("~/state/use-orchestration-command", () => ({ useOrchestrationCommand: () => () => {} }));
vi.mock("../chat/ReadOnlyThreadTimeline", () => ({
  ReadOnlyThreadTimeline: ({ children }: { children: () => ReactNode }) => children(),
}));

const agent = { name: "Kilo Code 3", role: "Builder", color: "#5b8cff", threadId: "t3" };

it("stops a working member from its own session, like Stop in a chat", async () => {
  const onStop = vi.fn();
  await using screen = await render(
    <TeamSessionPane
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      running={{ stopping: false, onStop }}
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
    />,
  );
  await expect.element(page.getByRole("button", { name: "Stop Kilo Code 3" })).toBeDisabled();
  await expect.element(page.getByText("Stopping…")).toBeVisible();

  await screen.rerender(
    <TeamSessionPane agent={agent} environmentId="env" cwd={undefined} onBack={() => {}} />,
  );
  await expect
    .element(page.getByRole("button", { name: "Stop Kilo Code 3" }))
    .not.toBeInTheDocument();
});

it("shows a busy, height-keeping blank while a session switch is in progress", async () => {
  await using _screen = await render(
    <TeamSessionPane agent={agent} environmentId="env" cwd={undefined} onBack={() => {}} opening />,
  );

  const busy = document.querySelector('[aria-busy="true"]');
  expect(busy).not.toBeNull();
  expect(busy!.className).toContain("flex-1");
  await expect.element(page.getByText("Opening session…")).toBeVisible();
  // The new session's header is already there; the old content is not.
  await expect.element(page.getByText("Kilo Code 3's session")).toBeVisible();
  await expect.element(page.getByText("Read-only.")).not.toBeInTheDocument();
});

it("resets the pane when the keyed session changes", async () => {
  const other = { name: "Kilo Code 4", role: "Reviewer", color: "#53d69a", threadId: "t4" };
  await using screen = await render(
    <TeamSessionPane
      key="t3"
      agent={agent}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      opening
    />,
  );

  await screen.rerender(
    <TeamSessionPane
      key="t4"
      agent={other}
      environmentId="env"
      cwd={undefined}
      onBack={() => {}}
      opening
    />,
  );

  await expect.element(page.getByText("Kilo Code 4's session")).toBeVisible();
  await expect.element(page.getByText("Kilo Code 3's session")).not.toBeInTheDocument();
  await expect.element(page.getByText("Opening session…")).toBeVisible();
});
