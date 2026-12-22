import { page, userEvent } from "vite-plus/test/browser";
import { describe, expect, it, vi } from "vite-plus/test";
import { scopedThreadKey } from "@ortres/client-runtime/environment";

import { render } from "../../test/render";
import { TEAM_SESSION_THREAD_TAG } from "./agentsWorkspace/teamSessionTag";

const state = vi.hoisted(() => ({
  threads: [] as Array<Record<string, unknown>>,
  lastVisitedAtById: {} as Record<string, string>,
  issuesSupported: false,
}));

vi.mock(
  import("../state/entities"),
  () =>
    ({
      useVisibleThreadShells: () => state.threads,
    }) as never,
);
vi.mock(
  import("../state/environments"),
  () =>
    ({
      usePullRequestsSupported: () => true,
      useIssuesSupported: () => state.issuesSupported,
    }) as never,
);
// The rail's account menu owns its own environment queries; these tests are about navigation.
vi.mock(import("./AppRailAccountButton"), () => ({ AppRailAccountButton: () => null }) as never);
vi.mock(import("../uiStateStore"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    useUiStateStore: (
      selector: (uiState: { threadLastVisitedAtById: Record<string, string> }) => unknown,
    ) => selector({ threadLastVisitedAtById: state.lastVisitedAtById }),
  } as never;
});
import { AppRail } from "./AppRail";

const thread = (id: string, overrides: Record<string, unknown> = {}) => ({
  environmentId: "environment-1",
  id,
  archivedAt: null,
  tags: [] as ReadonlyArray<string>,
  ...overrides,
});

const visitedAt = (id: string, at: string) => {
  state.lastVisitedAtById[
    scopedThreadKey({
      environmentId: "environment-1" as never,
      threadId: id as never,
    })
  ] = at;
};

const resetThreads = () => {
  state.threads.length = 0;
  for (const key of Object.keys(state.lastVisitedAtById)) delete state.lastVisitedAtById[key];
};

describe("Threads rail button", () => {
  it("does not open a team member's session", async () => {
    resetThreads();
    state.threads.push(thread("team-member", { tags: [TEAM_SESSION_THREAD_TAG] }));
    visitedAt("team-member", "2026-12-09T12:00:00.000Z");

    await page.viewport(1280, 800);
    await using screen = await render(<AppRail />, { router: "/marketplace" });
    await userEvent.click(screen.getByRole("button", { name: "Threads" }));

    await vi.waitFor(() => {
      expect(screen.router?.state.location.pathname).toBe("/");
    });
  });

  it("opens the last visited chat thread, not a busier or team session", async () => {
    resetThreads();
    state.threads.push(
      thread("team-member", {
        tags: [TEAM_SESSION_THREAD_TAG],
        updatedAt: "2026-12-09T12:45:00.000Z",
      }),
      thread("busy", { updatedAt: "2026-12-09T12:30:00.000Z" }),
      thread("chat", { updatedAt: "2026-12-09T09:00:00.000Z" }),
    );
    visitedAt("team-member", "2026-12-09T12:00:00.000Z");
    visitedAt("chat", "2026-12-09T11:00:00.000Z");

    await page.viewport(1280, 800);
    await using screen = await render(<AppRail />, { router: "/marketplace" });
    await userEvent.click(screen.getByRole("button", { name: "Threads" }));

    await vi.waitFor(() => {
      expect(screen.router?.state.location.pathname).toBe("/environment-1/chat");
    });
  });
});

describe("Tasks rail button", () => {
  it("uses the page's name, Tasks, not To-do list (#962)", async () => {
    resetThreads();
    await page.viewport(1280, 800);
    await using screen = await render(<AppRail />, { router: "/marketplace" });

    await expect.element(screen.getByRole("button", { name: "Tasks" })).toBeVisible();
    expect(screen.getByRole("button", { name: "To-do list" }).query()).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Tasks" }));
    await vi.waitFor(() => {
      expect(screen.router?.state.location.pathname).toBe("/tasks");
    });
  });
});

describe("Pull requests and issues rail button", () => {
  it("opens pull requests alone when the environment has no issue tracker", async () => {
    resetThreads();
    state.issuesSupported = false;

    await page.viewport(1280, 800);
    await using screen = await render(<AppRail />, { router: "/marketplace" });
    await userEvent.click(screen.getByRole("button", { name: "Pull requests", exact: true }));

    await vi.waitFor(() => {
      expect(screen.router?.state.location.pathname).toBe("/pull-requests");
    });
  });

  it("is one button that opens both lists together", async () => {
    resetThreads();
    state.issuesSupported = true;

    await page.viewport(1280, 800);
    await using screen = await render(<AppRail />, { router: "/marketplace" });
    expect(screen.getByRole("button", { name: "Issues", exact: true }).query()).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Pull requests and issues" }));

    await vi.waitFor(() => {
      expect(screen.router?.state.location).toMatchObject({
        pathname: "/issues",
        search: { kinds: "all", who: "all", status: "open" },
      });
    });
  });
});
