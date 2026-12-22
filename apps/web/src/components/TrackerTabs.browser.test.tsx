import { EnvironmentId, ProjectId } from "@ortres/contracts";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { TrackerTabs } from "./TrackerTabs";

const state = vi.hoisted(() => ({ navigate: vi.fn() }));

vi.mock(import("@tanstack/react-router"), async (original) => ({
  ...(await original()),
  useNavigate: (() => state.navigate) as never,
}));

const openTab = async (tab: string, ui: Parameters<typeof render>[0]) => {
  state.navigate.mockReset();
  await using screen = await render(ui);
  await userEvent.click(screen.getByRole("tab", { name: tab, exact: true }));
  return state.navigate.mock.calls;
};

// regression: SOLLBAI/Ortres#3799 a filter from an earlier visit opened the tab on an empty list
it("opens each tab on everything open, whatever filters an earlier visit left", async () => {
  localStorage.setItem(
    "t3.pullRequests.preferences",
    JSON.stringify({ involvement: "reviewing", state: "closed", q: "login", review: "approved" }),
  );
  localStorage.setItem(
    "t3.issues.preferences",
    JSON.stringify({ who: "assigned", status: "closed", assignee: "octocat", label: ["bug"] }),
  );
  expect(await openTab("Pull requests", <TrackerTabs active="issues" />)).toEqual([
    [{ to: "/pull-requests", search: { involvement: "all", state: "open" } }],
  ]);
  expect(await openTab("Issues", <TrackerTabs active="pull-requests" />)).toEqual([
    [{ to: "/issues", search: { who: "all", status: "open" } }],
  ]);
  localStorage.clear();
});

it("carries the project to the other tab, and ignores the active one", async () => {
  const project = {
    environmentId: EnvironmentId.make("env-1"),
    projectId: ProjectId.make("project-1"),
  };
  expect(await openTab("Issues", <TrackerTabs active="pull-requests" {...project} />)).toEqual([
    [{ to: "/issues", search: { who: "all", status: "open", ...project } }],
  ]);
  expect(await openTab("Issues", <TrackerTabs active="issues" {...project} />)).toEqual([]);
});
