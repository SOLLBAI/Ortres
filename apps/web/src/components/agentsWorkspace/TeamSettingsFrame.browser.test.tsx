import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
  useParams,
} from "@tanstack/react-router";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";

import { render } from "../../../test/render";
import { ConfirmDialogHost } from "../ConfirmDialogHost";
import { startMainAppLocationTracking } from "../sidebar/mainAppLocation";
import { TeamSettingsFrame } from "./TeamSettingsFrame";

vi.mock("../chat/GlobalVoiceInputIndicator", () => ({
  GlobalVoiceInputIndicator: () => null,
}));

const { project, providerOptions, workspace } = vi.hoisted(() => {
  const group = {
    id: "team-one",
    name: "Team One",
    description: "Ships the product.",
    color: "#6366f1",
    ownerIsUser: true,
    collapsed: false,
    requireApproval: false,
    memberWorktrees: false,
  };
  return {
    project: { id: "project-one", environmentId: "env-one", workspaceRoot: "/workspace" },
    providerOptions: [] as ReadonlyArray<never>,
    workspace: {
      state: { groups: [group], agents: [] as ReadonlyArray<object> },
      canOperate: true,
      updateGroup: vi.fn(),
      updateAgent: vi.fn(),
    },
  };
});

vi.mock("./AgentsWorkspaceContext", () => ({
  useAgentsWorkspaceContext: () => ({
    project,
    workspace,
    providerOptions,
    providers: [],
    marketplace: { items: [], error: null, loading: false, refresh: vi.fn() },
    selectConversation: vi.fn(),
  }),
}));

const rootRoute = createRootRoute({
  component: () => (
    <>
      <Outlet />
      <ConfirmDialogHost />
    </>
  ),
});

const agentsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/agents",
  component: Outlet,
});

function TeamSettingsRoute() {
  const { groupId } = useParams({ strict: false });
  return <TeamSettingsFrame groupId={groupId!} />;
}

const settingsRoute = createRoute({
  getParentRoute: () => agentsRoute,
  path: "/teams/$groupId/settings",
  component: TeamSettingsRoute,
});

function createAppRouter() {
  return createRouter({
    routeTree: rootRoute.addChildren([agentsRoute.addChildren([settingsRoute])]),
    history: createMemoryHistory({ initialEntries: ["/agents"] }),
  });
}

async function withSettings(
  run: (context: { router: ReturnType<typeof createAppRouter> }) => Promise<void>,
) {
  const router = createAppRouter();
  await router.load();
  await using _screen = await render(<RouterProvider router={router} />, { router: false });
  using _tracking = { [Symbol.dispose]: startMainAppLocationTracking(router) };
  await router.navigate({ href: "/agents/teams/team-one/settings" });
  await run({ router });
}

describe("TeamSettingsFrame", () => {
  it("opens in the create-style window with the team and section rail", async () => {
    vi.clearAllMocks();
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(1280, 900);
    await using _viewport = {
      [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
    };
    await withSettings(async () => {
      const dialog = page.getByRole("dialog", { name: "Team settings" });
      await expect.element(dialog).toBeVisible();
      await expect.element(dialog.getByText("Team One")).toBeVisible();
      await expect.element(dialog.getByText("Ask me first")).toBeVisible();

      await userEvent.click(dialog.getByRole("button", { name: "Code" }));
      await expect
        .element(dialog.getByText("Each member works in its own copy of the project"))
        .toBeVisible();
      await expect.element(dialog.getByText("Ask me first")).not.toBeInTheDocument();
    });
  });

  it("saves the changed group settings once, then closes", async () => {
    vi.clearAllMocks();
    await withSettings(async ({ router }) => {
      const dialog = page.getByRole("dialog", { name: "Team settings" });
      await userEvent.click(dialog.getByRole("button", { name: /^Ask me first/ }));
      await expect.element(dialog.getByText("Unsaved changes")).toBeVisible();

      await userEvent.click(dialog.getByRole("button", { name: "Save" }));
      await vi.waitFor(() => expect(workspace.updateGroup).toHaveBeenCalledTimes(1));
      expect(workspace.updateGroup).toHaveBeenCalledWith(
        "team-one",
        expect.objectContaining({ requireApproval: true }),
      );
      await expect.element(dialog).not.toBeInTheDocument();
      await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
    });
  });

  it("asks before closing with unsaved changes", async () => {
    vi.clearAllMocks();
    await withSettings(async ({ router }) => {
      const dialog = page.getByRole("dialog", { name: "Team settings" });
      await userEvent.click(dialog.getByRole("button", { name: /^Ask me first/ }));
      await expect.element(dialog.getByText("Unsaved changes")).toBeVisible();

      await userEvent.keyboard("{Escape}");
      const confirm = page.getByRole("alertdialog");
      await expect.element(confirm.getByText("Discard your changes?")).toBeVisible();
      await userEvent.click(confirm.getByRole("button", { name: "Cancel" }));
      await expect.element(dialog).toBeVisible();

      await userEvent.click(dialog.getByRole("button", { name: "Close" }));
      await expect.element(page.getByRole("alertdialog")).toBeVisible();
      await userEvent.click(page.getByRole("button", { name: "Confirm" }));

      await expect.element(dialog).not.toBeInTheDocument();
      await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
      expect(workspace.updateGroup).not.toHaveBeenCalled();
    });
  });

  it("asks before a backdrop press discards unsaved changes", async () => {
    vi.clearAllMocks();
    const viewport = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(1280, 900);
    await using _viewport = {
      [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
    };
    await withSettings(async ({ router }) => {
      const dialog = page.getByRole("dialog", { name: "Team settings" });
      await userEvent.click(dialog.getByRole("button", { name: /^Ask me first/ }));
      await expect.element(dialog.getByText("Unsaved changes")).toBeVisible();

      await userEvent.click(dialog.element().parentElement!, { position: { x: 4, y: 4 } });
      const confirm = page.getByRole("alertdialog");
      await expect.element(confirm.getByText("Discard your changes?")).toBeVisible();
      await userEvent.click(confirm.getByRole("button", { name: "Cancel" }));

      await expect.element(dialog.getByText("Unsaved changes")).toBeVisible();
      expect(router.state.location.pathname).toBe("/agents/teams/team-one/settings");
    });
  });

  it("stages apply-to-all until Save, so Discard leaves members unchanged", async () => {
    vi.clearAllMocks();
    workspace.state.agents = [
      { id: "member-one", name: "Member One", groupId: "team-one", followsTeamAccess: true },
    ];
    using _agents = {
      [Symbol.dispose]: () => {
        workspace.state.agents = [];
      },
    };
    await withSettings(async ({ router }) => {
      const dialog = page.getByRole("dialog", { name: "Team settings" });
      await userEvent.click(dialog.getByRole("button", { name: "Access" }));
      await userEvent.click(dialog.getByRole("radio", { name: "Full access" }));
      await userEvent.click(dialog.getByRole("button", { name: "Apply full access to 1 members" }));
      const apply = page.getByRole("alertdialog");
      await userEvent.click(apply.getByRole("button", { name: "Apply to all" }));
      await expect.element(apply).not.toBeInTheDocument();
      expect(workspace.updateAgent).not.toHaveBeenCalled();

      await userEvent.click(dialog.getByRole("button", { name: "Close" }));
      await userEvent.click(page.getByRole("button", { name: "Confirm" }));
      await expect.element(dialog).not.toBeInTheDocument();
      await vi.waitFor(() => expect(router.state.location.pathname).toBe("/agents"));
      expect(workspace.updateAgent).not.toHaveBeenCalled();
      expect(workspace.updateGroup).not.toHaveBeenCalled();
    });
  });

  it("saves only the changed settings and applies staged access to following members", async () => {
    vi.clearAllMocks();
    workspace.state.agents = [
      { id: "member-one", name: "Member One", groupId: "team-one", followsTeamAccess: true },
    ];
    using _agents = {
      [Symbol.dispose]: () => {
        workspace.state.agents = [];
      },
    };
    await withSettings(async () => {
      const dialog = page.getByRole("dialog", { name: "Team settings" });
      await userEvent.click(dialog.getByRole("button", { name: "Access" }));
      await userEvent.click(dialog.getByRole("radio", { name: "Full access" }));
      await userEvent.click(dialog.getByRole("button", { name: "Apply full access to 1 members" }));
      await userEvent.click(page.getByRole("button", { name: "Apply to all" }));

      await userEvent.click(dialog.getByRole("button", { name: "Save" }));
      await vi.waitFor(() => expect(workspace.updateGroup).toHaveBeenCalledTimes(1));
      expect(workspace.updateGroup).toHaveBeenCalledWith("team-one", {
        defaultExecutionMode: "autonomous",
      });
      expect(workspace.updateAgent).toHaveBeenCalledWith("member-one", {
        executionMode: "autonomous",
        followsTeamAccess: false,
      });
    });
  });
});
