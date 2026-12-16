import { scopedProjectKey, scopeProjectRef } from "@ortres/client-runtime/environment";
import { threadKey } from "@ortres/client-runtime/state/entities";
import {
  type AgentProfile,
  type AgentProfileId,
  EnvironmentId,
  ProjectId,
  ThreadId,
} from "@ortres/contracts";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../test/render";
import { openCommandPalette } from "../commandPaletteBus";
import { dispatchCommandPalette, useCommandPaletteStore } from "../commandPaletteStore";
import { DraftId, useComposerDraftStore } from "../composerDraftStore";
import { LAST_USED_PROJECT_STORAGE_KEY } from "../hooks/useHandleNewThread";
import { removeLocalStorageItem } from "../hooks/useLocalStorage";
import { makeThreadFixture } from "../test-fixtures";
import type { Project, Thread } from "../types";
import { createAgent } from "./agentsWorkspace/workspaceData";
import { workspaceLocalStore } from "./agentsWorkspace/workspaceLocalStore";
import type { AgentsWorkspaceState, WorkspaceGroup } from "./agentsWorkspace/types";
import { CommandPalette } from "./CommandPalette";

const entities = vi.hoisted(() => ({
  projects: [] as ReadonlyArray<Project>,
  threads: [] as ReadonlyArray<Thread>,
  activeThread: undefined as Thread | undefined,
  delegatedUnderParent: new Set<string>() as ReadonlySet<string>,
  agentProfiles: null as ReadonlyArray<AgentProfile> | null,
  handleNewThread: vi.fn(
    async (_projectRef: unknown): Promise<{ draftId: DraftId; threadId: ThreadId } | null> => null,
  ),
}));
vi.mock("./chat/useAgentProfiles", () => ({
  useAgentProfiles: () => entities.agentProfiles,
}));
vi.mock("../state/server", async (original) => {
  const actual = await original<typeof import("../state/server")>();
  const { Atom } = await import("effect/reactivity");
  const { compileResolvedKeybindingsConfig } = await import("@ortres/shared/keybindings");
  const { THREAD_JUMP_KEYBINDING_COMMANDS } = await import("@ortres/contracts");
  // The default jump bindings are desktop-only; these hold in the browser too.
  const jumpBindings = compileResolvedKeybindingsConfig(
    THREAD_JUMP_KEYBINDING_COMMANDS.map((command, index) => ({
      key: `mod+${index + 1}`,
      command,
    })),
  );
  return { ...actual, primaryServerKeybindingsAtom: Atom.make(jumpBindings) };
});
vi.mock("../hooks/useHandleNewThread", async (original) => {
  const actual = await original<typeof import("../hooks/useHandleNewThread")>();
  return {
    ...actual,
    useHandleNewThread: () => ({
      ...actual.useHandleNewThread(),
      activeThread: entities.activeThread ?? null,
      handleNewThread: entities.handleNewThread,
    }),
  };
});
vi.mock("../state/entities", async (original) => ({
  ...(await original<typeof import("../state/entities")>()),
  useProjects: () => entities.projects,
  useVisibleThreadShells: () => entities.threads,
  useDelegatedUnderParent: () => entities.delegatedUnderParent,
}));

function setup(state: Partial<typeof entities> = {}) {
  // Earlier browser test files share this origin's localStorage; a remembered project
  // that is not listed here hides the default "New thread in <project>" row.
  removeLocalStorageItem(LAST_USED_PROJECT_STORAGE_KEY);
  useCommandPaletteStore.setState(useCommandPaletteStore.getInitialState(), true);
  entities.projects = state.projects ?? [];
  entities.threads = state.threads ?? [];
  entities.activeThread = state.activeThread;
  entities.delegatedUnderParent = state.delegatedUnderParent ?? new Set();
  entities.agentProfiles = state.agentProfiles ?? null;
  entities.handleNewThread.mockClear();
}

function makeProject(title: string): Project {
  return {
    id: ProjectId.make(title),
    environmentId: EnvironmentId.make("local"),
    title,
    workspaceRoot: `/work/${title}`,
    repositoryIdentity: null,
    defaultModelSelection: null,
    createdAt: "2026-03-01T00:00:00.000Z",
    updatedAt: "2026-03-01T00:00:00.000Z",
    scripts: [],
  };
}

describe("CommandPalette open intents", () => {
  it("drags a searched thread into the current composer without navigating", async () => {
    const environmentId = EnvironmentId.make("remote");
    const threadId = ThreadId.make("dragged-thread");
    setup({
      threads: [makeThreadFixture({ environmentId, id: threadId, title: "Drag this thread" })],
    });
    const onDrop = vi.fn();
    await using screen = await render(
      <CommandPalette>
        <div
          data-thread-context-drop="true"
          ref={(node) => {
            node?.addEventListener("t3-thread-context-drop", onDrop);
          }}
          style={{ position: "fixed", bottom: 0, width: 300, height: 100 }}
        >
          Composer
        </div>
      </CommandPalette>,
    );
    const pathname = screen.router?.state.location.pathname;
    openCommandPalette({ query: "Drag this thread" });
    const row = page.getByRole("option", { name: /Drag this thread/ });
    await expect.element(row).toBeVisible();
    const bounds = row.element().getBoundingClientRect();
    const pointer = (type: string, x: number, y: number) =>
      new PointerEvent(type, {
        bubbles: true,
        cancelable: true,
        pointerId: 1,
        isPrimary: true,
        button: 0,
        buttons: type === "pointerup" ? 0 : 1,
        clientX: x,
        clientY: y,
      });
    await act(() => {
      row.element().dispatchEvent(pointer("pointerdown", bounds.x + 20, bounds.y + 10));
      document.dispatchEvent(pointer("pointermove", bounds.x + 30, bounds.y + 20));
    });
    expect(useCommandPaletteStore.getState().open).toBe(false);
    await act(() => {
      document.dispatchEvent(pointer("pointermove", 50, window.innerHeight - 30));
      document.dispatchEvent(pointer("pointerup", 50, window.innerHeight - 30));
    });
    expect(onDrop).toHaveBeenCalledOnce();
    expect((onDrop.mock.calls[0]![0] as CustomEvent).detail).toEqual([
      { environmentId, threadId, title: "Drag this thread" },
    ]);
    expect(screen.router?.state.location.pathname).toBe(pathname);
  });

  it("opens New thread in... with focus in the search input, not the Back button", async () => {
    setup();
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ open: "new-thread-in" });

    await expect.element(page.getByPlaceholder("Search...")).toHaveFocus();
  });

  it("highlights the first project when New thread in... opens from the root list", async () => {
    const environmentId = EnvironmentId.make("local");
    const project = (id: string, title: string): Project => ({
      id: ProjectId.make(id),
      environmentId,
      title,
      workspaceRoot: `/work/${id}`,
      repositoryIdentity: null,
      defaultModelSelection: null,
      createdAt: "2026-03-01T00:00:00.000Z",
      updatedAt: "2026-03-01T00:00:00.000Z",
      scripts: [],
    });
    setup({
      projects: [project("acme", "Acme"), project("beta", "Beta"), project("gamma", "Gamma")],
    });
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({});
    await expect
      .element(page.getByPlaceholder("Search commands, projects, and threads..."))
      .toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect
      .element(page.getByRole("option", { name: /^New thread in\.\.\./ }))
      .toHaveAttribute("data-highlighted");
    await userEvent.keyboard("{Enter}");

    await expect.element(page.getByPlaceholder("Search...")).toHaveFocus();
    await expect.element(page.getByRole("option").first()).toHaveAttribute("data-highlighted");
    await expect.element(page.getByRole("option").nth(1)).not.toHaveAttribute("data-highlighted");
  });

  it("opens a search intent with its query in the focused input", async () => {
    setup();
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ query: "acme" });

    const input = page.getByPlaceholder("Search commands, projects, and threads...");
    await expect.element(input).toHaveFocus();
    await expect.element(input).toHaveValue("acme");
  });

  it("opens a searched project's latest listed thread, not a newer subagent, delegated task, or parked thread", async () => {
    const environmentId = EnvironmentId.make("local");
    const projectId = ProjectId.make("acme");
    const parentId = ThreadId.make("parent");
    const delegatedId = ThreadId.make("delegated");
    setup({
      delegatedUnderParent: new Set([threadKey({ environmentId, threadId: delegatedId })]),
      projects: [
        {
          id: projectId,
          environmentId,
          title: "Acme",
          workspaceRoot: "/work/acme",
          repositoryIdentity: null,
          defaultModelSelection: null,
          createdAt: "2026-03-01T00:00:00.000Z",
          updatedAt: "2026-03-01T00:00:00.000Z",
          scripts: [],
        },
      ],
      threads: [
        makeThreadFixture({
          id: parentId,
          environmentId,
          projectId,
          latestUserMessageAt: "2026-03-02T00:00:00.000Z",
        }),
        makeThreadFixture({
          id: ThreadId.make("subagent"),
          environmentId,
          projectId,
          updatedAt: "2026-03-03T00:00:00.000Z",
          lineage: {
            rootThreadId: parentId,
            parentThreadId: parentId,
            relationshipToParent: "subagent",
          },
        }),
        makeThreadFixture({
          id: delegatedId,
          environmentId,
          projectId,
          latestUserMessageAt: "2026-03-04T00:00:00.000Z",
        }),
        makeThreadFixture({
          id: ThreadId.make("settled"),
          environmentId,
          projectId,
          latestUserMessageAt: "2026-03-05T00:00:00.000Z",
          settledOverride: "settled",
        }),
        makeThreadFixture({
          id: ThreadId.make("snoozed"),
          environmentId,
          projectId,
          latestUserMessageAt: "2026-03-06T00:00:00.000Z",
          snoozedUntil: "2999-01-01T00:00:00.000Z",
        }),
      ],
    });
    await using screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ query: "Acme" });
    await page.getByRole("option", { name: /Acme/ }).first().click();

    await vi.waitFor(() => expect(screen.router?.state.location.pathname).toBe("/local/parent"));
  });

  it("starts a thread in an open copy when the current project's copy is archived", async () => {
    const repositoryIdentity = {
      canonicalKey: "github.com/example/acme",
      locator: {
        source: "git-remote" as const,
        remoteName: "origin",
        remoteUrl: "https://github.com/example/acme.git",
      },
    };
    const archived = {
      ...makeProject("acme"),
      repositoryIdentity,
      archivedAt: "2026-03-02T00:00:00.000Z",
    };
    const open = {
      ...makeProject("acme"),
      environmentId: EnvironmentId.make("remote"),
      repositoryIdentity,
    };
    setup({
      projects: [archived, open],
      activeThread: makeThreadFixture({
        environmentId: archived.environmentId,
        projectId: archived.id,
      }),
    });
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ open: "new-thread-in" });
    await page.getByRole("option", { name: /acme/i }).click();

    await vi.waitFor(() =>
      expect(entities.handleNewThread).toHaveBeenCalledWith({
        environmentId: open.environmentId,
        projectId: open.id,
      }),
    );
  });

  it("numbers filtered New thread in... rows from 1 and jumps to them", async () => {
    using _platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    setup({ projects: [makeProject("server"), makeProject("lima")] });
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ open: "new-thread-in" });
    await userEvent.fill(page.getByPlaceholder("Search..."), "li");
    await expect.element(page.getByRole("option", { name: /server/ })).not.toBeInTheDocument();
    await expect.element(page.getByRole("option", { name: /lima/ })).toMatchTextContent("Ctrl+1");
    await userEvent.keyboard("{Control>}1{/Control}");

    await vi.waitFor(() =>
      expect(entities.handleNewThread).toHaveBeenCalledWith({
        environmentId: EnvironmentId.make("local"),
        projectId: ProjectId.make("lima"),
      }),
    );
  });

  it("opens the Agents, Marketplace and Tasks pages", async () => {
    for (const [title, pathname] of [
      ["Open agents", "/agents"],
      ["Open marketplace", "/marketplace"],
      ["Open tasks", "/tasks"],
    ] as const) {
      setup();
      await using screen = await render(<CommandPalette>{null}</CommandPalette>);

      openCommandPalette({ query: title });
      await page.getByRole("option", { name: new RegExp(`^${title}`) }).click();

      await vi.waitFor(() => expect(screen.router?.state.location.pathname).toBe(pathname));
    }
  });

  it("starts a new thread as an agent profile, offered only when there are profiles", async () => {
    const project = makeProject("acme");
    const projectRef = scopeProjectRef(project.environmentId, project.id);
    const profile = (id: string, archivedAt: string | null) =>
      ({
        id: id as AgentProfileId,
        name: id,
        instructions: "",
        archivedAt,
        revision: "1",
        instructionsVisible: true,
        instructionsLength: 0,
        createdAt: "2026-01-01T00:00:00.000Z",
        updatedAt: "2026-01-01T00:00:00.000Z",
      }) as AgentProfile;
    setup({ projects: [project], agentProfiles: [] });
    const draftId = DraftId.make("profile-draft");
    const threadId = ThreadId.make("profile-thread");
    useComposerDraftStore.setState(useComposerDraftStore.getInitialState(), true);
    useComposerDraftStore
      .getState()
      .setLogicalProjectDraftThreadId(scopedProjectKey(projectRef), projectRef, draftId, {
        threadId,
      });
    entities.handleNewThread.mockResolvedValueOnce({ draftId, threadId });
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ query: "New thread" });
    await expect.element(page.getByRole("option", { name: /^New thread in\.\.\./ })).toBeVisible();
    await expect
      .element(page.getByRole("option", { name: /^New thread as agent profile/ }))
      .not.toBeInTheDocument();
    await userEvent.keyboard("{Escape}");

    entities.agentProfiles = [profile("Reviewer", null), profile("Retired", "2026-02-01")];
    openCommandPalette({ query: "New thread as agent profile" });
    await page.getByRole("option", { name: /^New thread as agent profile/ }).click();
    await expect.element(page.getByRole("option", { name: /Retired/ })).not.toBeInTheDocument();
    await page.getByRole("option", { name: /Reviewer/ }).click();

    await vi.waitFor(() => expect(entities.handleNewThread).toHaveBeenCalledWith(projectRef));
    await vi.waitFor(() =>
      expect(useComposerDraftStore.getState().getDraftSession(draftId)?.agentProfileId).toBe(
        "Reviewer",
      ),
    );
  });

  it("leaves a submenu only on a fresh, unmodified Backspace", async () => {
    setup({ projects: [makeProject("Acme"), makeProject("Beta")] });
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({});
    const rootInput = page.getByPlaceholder("Search commands, projects, and threads...");
    await expect.element(rootInput).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect
      .element(page.getByRole("option", { name: /^New thread in\.\.\./ }))
      .toHaveAttribute("data-highlighted");
    await userEvent.keyboard("{Enter}");

    const submenuInput = page.getByPlaceholder("Search...");
    await expect.element(submenuInput).toHaveFocus();

    for (const init of [
      { repeat: true },
      { ctrlKey: true },
      { isComposing: true },
    ] satisfies ReadonlyArray<KeyboardEventInit>) {
      const event = new KeyboardEvent("keydown", {
        key: "Backspace",
        bubbles: true,
        cancelable: true,
        ...init,
      });
      await act(() => submenuInput.element().dispatchEvent(event));
      expect(event.defaultPrevented).toBe(false);
      await expect.element(submenuInput).toBeVisible();
    }

    await userEvent.keyboard("{Backspace}");
    await expect.element(rootInput).toHaveFocus();
  });

  it("ignores repeated Escape keydowns after stepping back from file search", async () => {
    setup();
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({});
    const palette = page.getByTestId("command-palette");
    await expect.element(palette).toHaveAttribute("data-palette-mode", "command");

    await act(() => {
      dispatchCommandPalette({
        _tag: "OpenChildSearch",
        mode: "files",
        context: { query: "", linkedThreadSearch: null },
      });
    });
    await expect.element(palette).toHaveAttribute("data-palette-mode", "files");

    await userEvent.keyboard("{Escape}");
    await expect.element(palette).toHaveAttribute("data-palette-mode", "command");
    await expect
      .element(page.getByPlaceholder("Search commands, projects, and threads..."))
      .toHaveFocus();

    await act(() => {
      document.activeElement?.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          repeat: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(useCommandPaletteStore.getState().open).toBe(true);
    await expect.element(palette).toHaveAttribute("data-palette-mode", "command");

    await userEvent.keyboard("{Escape}");
    await expect.element(palette).not.toBeInTheDocument();
  });

  it("lists recent teams and agents, searches them, and opens the team", async () => {
    const project = makeProject("Acme");
    setup({ projects: [project] });
    const manager = createAgent({ name: "Kilo Code 8", role: "Manager", groupId: "dev" });
    const group: WorkspaceGroup = {
      id: "dev",
      name: "Development Team",
      description: "Builds the product",
      color: "#5b8cff",
      collapsed: false,
      leaderId: manager.id,
      deputyId: manager.id,
    };
    const workspace: AgentsWorkspaceState = {
      version: 1,
      projectId: project.id,
      agents: [manager],
      edges: [],
      groups: [group],
      tasks: [],
      messages: {
        dev: [{ id: "m1", role: "agent", text: "Ready", at: "2026-01-02T10:00:00.000Z" }],
      },
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "2026-01-02T10:00:00.000Z",
    };
    await workspaceLocalStore.save(workspace);
    await using screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({});
    await expect.element(page.getByText("Teams", { exact: true })).toBeVisible();
    const teamRow = page.getByRole("option", { name: /^Development Team/ });
    await expect.element(teamRow).toBeVisible();
    await expect.element(page.getByRole("option", { name: /^Kilo Code 8/ })).toBeVisible();

    await userEvent.click(teamRow);
    await vi.waitFor(() => expect(screen.router?.state.location.pathname).toBe("/agents"));
    expect(screen.router?.state.location.href).toContain("team=dev");

    openCommandPalette({ query: "kilo code 8" });
    const agentRow = page.getByRole("option", { name: /^Kilo Code 8/ });
    await expect.element(agentRow).toBeVisible();
    await expect.element(agentRow).toMatchTextContent(/Manager · Development Team/);
  });

  it("shows a few agent matches and reveals the rest behind Show all", async () => {
    const project = makeProject("Acme");
    setup({ projects: [project] });
    const agents = Array.from({ length: 6 }, (_, index) =>
      createAgent({ name: `Reviewer ${index + 1}`, role: "Code reviewer" }),
    );
    const workspace: AgentsWorkspaceState = {
      version: 1,
      projectId: project.id,
      agents,
      edges: [],
      groups: [],
      tasks: [],
      messages: {},
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "2026-01-02T10:00:00.000Z",
    };
    await workspaceLocalStore.save(workspace);
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ query: "reviewer" });
    const showAll = page.getByRole("option", { name: /^Show all 6/ });
    await expect.element(showAll).toBeVisible();
    expect(page.getByRole("option", { name: /^Reviewer \d/ }).all()).toHaveLength(5);

    await userEvent.click(showAll);
    await vi.waitFor(() =>
      expect(page.getByRole("option", { name: /^Reviewer \d/ }).all()).toHaveLength(6),
    );
  });

  it("shows a team's attention status and failed count, like the Agents header", async () => {
    const project = makeProject("Acme");
    setup({ projects: [project] });
    const failed = {
      ...createAgent({ name: "Kilo Code 1", role: "Manager", groupId: "dev" }),
      status: "failed" as const,
    };
    const idle = createAgent({ name: "Kilo Code 2", role: "Engineer", groupId: "dev" });
    const group: WorkspaceGroup = {
      id: "dev",
      name: "Development Team",
      description: "Builds the product",
      color: "#5b8cff",
      collapsed: false,
      leaderId: failed.id,
      deputyId: failed.id,
    };
    const workspace: AgentsWorkspaceState = {
      version: 1,
      projectId: project.id,
      agents: [failed, idle],
      edges: [],
      groups: [group],
      tasks: [],
      messages: {
        dev: [{ id: "m1", role: "agent", text: "Ready", at: "2026-01-02T10:00:00.000Z" }],
      },
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "2026-01-02T10:00:00.000Z",
    };
    await workspaceLocalStore.save(workspace);
    await using _screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({});
    const teamRow = page.getByRole("option", { name: /^Development Team/ });
    await expect.element(teamRow).toBeVisible();
    await expect.element(teamRow).toMatchTextContent(/2 members · Needs attention · 1 failed/);
  });

  it("offers the Agents create actions and opens their forms", async () => {
    const project = makeProject("Acme");
    setup({ projects: [project] });
    await using screen = await render(<CommandPalette>{null}</CommandPalette>);

    openCommandPalette({ query: "create" });
    for (const title of ["Create agent", "Create a team", "Browse templates"]) {
      await expect
        .element(page.getByRole("option", { name: new RegExp(`^${title}`) }))
        .toBeVisible();
    }

    await page.getByRole("option", { name: /^Create agent/ }).click();
    await vi.waitFor(() => expect(screen.router?.state.location.pathname).toBe("/agents/new"));
    expect(screen.router?.state.location.href).toContain("type=agent");
  });
});
