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

it("opens the tabs on everyone's open work, whatever person was remembered", async () => {
  localStorage.setItem(
    "t3.issues.preferences",
    JSON.stringify({ who: "assigned", status: "open", assignee: "octocat", label: ["bug"] }),
  );
  expect(await openTab("Issues", <TrackerTabs active="all" />)).toEqual([
    [{ to: "/issues", search: { who: "all", status: "open", label: ["bug"], q: undefined } }],
  ]);
  expect(await openTab("All", <TrackerTabs active="issues" />)).toEqual([
    [{ to: "/issues", search: { kinds: "all", who: "all", status: "open", q: undefined } }],
  ]);
  localStorage.clear();
});

it("carries the search, person and project to the next tab, and ignores the active one", async () => {
  const shared = {
    q: "login",
    assignee: "octocat",
    environmentId: EnvironmentId.make("env-1"),
    projectId: ProjectId.make("project-1"),
  };
  expect(await openTab("Pull requests", <TrackerTabs active="all" shared={shared} />)).toEqual([
    [
      {
        to: "/pull-requests",
        search: {
          involvement: "all",
          state: "open",
          q: "login",
          assignedTo: "octocat",
          environmentId: "env-1",
          projectId: "project-1",
        },
      },
    ],
  ]);
  expect(await openTab("All", <TrackerTabs active="all" shared={shared} />)).toEqual([]);
});
