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
  const screen = await render(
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
