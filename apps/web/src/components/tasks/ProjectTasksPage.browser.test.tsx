import "~/index.css";
import { TaskError, type Task } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import { AsyncResult, Atom } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

const state = vi.hoisted(() => ({
  tasks: null as unknown,
  failing: new Map<string, string>(),
  calls: [] as Array<{ label: string; input: unknown }>,
}));

vi.mock(import("../../state/entities"), async (original) => ({
  ...(await original()),
  useProjects: (() => [{ id: "project", environmentId: "local", title: "Project" }]) as never,
}));

vi.mock(import("./useProjectAssignableAgents"), async (original) => ({
  ...(await original()),
  useProjectAssignableAgents: () => [
    { id: "agent-1", name: "Kilo Code 1", role: "Manager", teamName: "Development Team" },
    { id: "agent-2", name: "Kilo Code 3", role: "Member", teamName: "Development Team" },
  ],
}));

vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  const { Atom } = await import("effect/reactivity");
  const allowed = Atom.make(true);
  const command = (label: string) => ({ label, permissionAtom: () => allowed });
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      tasksLive: () => state.tasks,
      createTask: command("create"),
      updateTask: command("update"),
      setTaskStatus: command("status"),
      confirmTask: command("confirm"),
      deleteTask: command("delete"),
    } as never,
  };
});

vi.mock(import("../../state/use-atom-command"), () => ({
  useAtomCommand: ((command: { label: string }) => async (value: { input: unknown }) => {
    state.calls.push({ label: command.label, input: value.input });
    const message = state.failing.get(command.label);
    return message === undefined
      ? AsyncResult.success({ task: value.input })
      : AsyncResult.failure(Cause.fail(new TaskError({ message })));
  }) as never,
}));

import { act, render } from "../../../test/render";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { ConfirmDialogHost } from "../ConfirmDialogHost";
import { ToastProvider } from "../ui/toast";
import { ProjectTasksPage } from "./ProjectTasksPage";

function makeTask(id: string, title: string, status: Task["status"]) {
  return {
    id,
    projectId: "project",
    title,
    description: "",
    status,
    priority: "medium",
    phase: "implementation",
    assignedAgent: null,
    blockedReason: null,
    dependencies: [],
    updates: [],
    progress: 0,
  } as unknown as Task;
}

function setup(tasks: ReadonlyArray<Task>, failing: Record<string, string> = {}) {
  // A fresh atom per test, so the shared registry never serves the previous list.
  state.tasks = Atom.make(AsyncResult.success({ tasks }));
  state.failing = new Map(Object.entries(failing));
  state.calls = [];
}

it("lists a cancelled task in the collapsed Closed group and reopens it", async () => {
  setup([makeTask("open", "Write docs", "todo"), makeTask("old", "Old plan", "cancelled")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  await expect.element(screen.getByText("2 tasks · 1 closed")).toBeVisible();
  await expect.element(screen.getByText("Old plan")).not.toBeInTheDocument();

  await screen.getByRole("button", { name: /Closed/ }).click();
  await expect.element(screen.getByText("Old plan")).toBeVisible();
  await expect.element(screen.getByText("Cancelled", { exact: true })).toBeVisible();

  await screen.getByRole("button", { name: "Reopen" }).click();
  await vi.waitFor(() =>
    expect(state.calls).toEqual([{ label: "status", input: { id: "old", status: "todo" } }]),
  );
});

it("keeps an agent's status change when only the title is edited", async () => {
  setup([makeTask("task", "Draft", "todo")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  await screen.getByText("Draft").click();
  const dialog = page.getByRole("dialog", { name: "Edit task" });
  await expect.element(dialog).toBeVisible();

  // The agent starts the task while the dialog is open; the dialog keeps its opening snapshot.
  await act(async () => {
    appAtomRegistry.set(
      state.tasks as Atom.Writable<unknown>,
      AsyncResult.success({ tasks: [makeTask("task", "Draft", "in_progress")] }),
    );
  });

  const title = dialog.getByRole("textbox", { name: "Task title" });
  await userEvent.clear(title);
  await userEvent.type(title, "Final draft");
  await dialog.getByRole("button", { name: "Save changes" }).click();

  await vi.waitFor(() =>
    expect(state.calls).toEqual([{ label: "update", input: { id: "task", title: "Final draft" } }]),
  );
});

it("requires confirmation before deleting a task, with cancel and confirm", async () => {
  setup([makeTask("task", "Draft", "todo")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
      <ConfirmDialogHost />
    </ToastProvider>,
  );

  await screen.getByText("Draft").click();
  const dialog = page.getByRole("dialog", { name: "Edit task" });
  await expect.element(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Delete task" }).click();

  const confirmation = page.getByRole("alertdialog");
  await expect.element(confirmation).toBeVisible();
  expect(confirmation.element().textContent).toContain('Delete "Draft"?');
  expect(state.calls.some((call) => call.label === "delete")).toBe(false);

  await confirmation.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect.element(confirmation).not.toBeInTheDocument();
  expect(state.calls.some((call) => call.label === "delete")).toBe(false);

  await dialog.getByRole("button", { name: "Delete task" }).click();
  await confirmation.getByRole("button", { name: "Confirm", exact: true }).click();
  await vi.waitFor(() =>
    expect(state.calls).toContainEqual({ label: "delete", input: { id: "task" } }),
  );
});

it("keeps the dialog open with the typed input when the save fails", async () => {
  setup([makeTask("task", "Draft", "in_progress")], {
    status: "That task no longer exists.",
  });
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  await screen.getByText("Draft").click();
  const dialog = page.getByRole("dialog", { name: "Edit task" });
  await expect.element(dialog).toBeVisible();
  // The user may set every board status except the agent-only Failed.
  await expect
    .element(dialog.getByRole("button", { name: "In progress", exact: true }))
    .toBeVisible();
  await expect.element(dialog.getByRole("button", { name: "In review" })).toBeVisible();
  await expect.element(dialog.getByRole("button", { name: "Done", exact: true })).toBeVisible();
  await expect.element(dialog.getByRole("button", { name: "Failed" })).not.toBeInTheDocument();

  const title = dialog.getByRole("textbox", { name: "Task title" });
  await userEvent.clear(title);
  await userEvent.type(title, "Final draft");
  await dialog.getByRole("button", { name: "Cancelled" }).click();
  await dialog.getByRole("button", { name: "Save changes" }).click();

  await expect.element(page.getByText("That task no longer exists.")).toBeVisible();
  await expect.element(dialog).toBeVisible();
  await expect.element(title).toHaveValue("Final draft");
  expect(state.calls.map((call) => call.label)).toEqual(["update", "status"]);
});

it("translates the task card phase and dependency count", async () => {
  setup([
    {
      ...makeTask("task", "Draft", "todo"),
      dependencies: ["dep-a", "dep-b"],
    } as unknown as Task,
  ]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  await expect.element(screen.getByText("Implementation", { exact: true })).toBeVisible();
  await expect.element(screen.getByText("2 deps", { exact: true })).toBeVisible();
  await expect.element(screen.getByText("implementation", { exact: true })).not.toBeInTheDocument();
});

it("shows translated labels in the create dialog pickers", async () => {
  setup([makeTask("task", "Draft", "todo")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  await screen.getByRole("button", { name: "Create task" }).click();
  const dialog = page.getByRole("dialog", { name: "Create task" });
  await expect.element(dialog).toBeVisible();
  await expect.element(dialog.getByText("Medium", { exact: true })).toBeVisible();
  await expect.element(dialog.getByText("Implementation", { exact: true })).toBeVisible();
  await expect.element(dialog.getByText("To do", { exact: true })).toBeVisible();
});

it("creates a task assigned to one of the project's agents", async () => {
  setup([]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );
  await screen.getByRole("button", { name: "Create task" }).click();
  const dialog = page.getByRole("dialog", { name: "Create task" });
  await expect.element(dialog).toBeVisible();

  await dialog.getByRole("combobox", { name: /Assigned agent/ }).click();
  await page.getByRole("option", { name: /Kilo Code 1/ }).click();

  await userEvent.type(dialog.getByRole("textbox", { name: "Task title" }), "Write docs");
  await dialog.getByRole("button", { name: "Create task" }).click();

  await vi.waitFor(() =>
    expect(state.calls).toContainEqual({
      label: "create",
      input: {
        projectId: "project",
        title: "Write docs",
        priority: "medium",
        phase: "implementation",
        status: "todo",
        assignedAgent: "Kilo Code 1",
      },
    }),
  );
});

it("moves a task to another column by drag and drop", async () => {
  setup([makeTask("task", "Draft", "todo")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );
  const drag = async (targetStatus: string) => {
    const column = document.querySelector(`[data-task-column="${targetStatus}"]`);
    const card = screen.getByRole("button", { name: /Draft/ }).element();
    const dataTransfer = new DataTransfer();
    await act(async () => {
      card.dispatchEvent(
        new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer }),
      );
      column?.dispatchEvent(
        new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer }),
      );
      // oxlint-disable-next-line t3code/no-real-time-wait-in-tests, t3code/no-frame-waits-in-browser-tests -- one macrotask lets React commit the drag state before drop; the assertion itself is event-driven via vi.waitFor
      await new Promise((resolve) => setTimeout(resolve, 0));
      column?.dispatchEvent(
        new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer }),
      );
    });
  };

  await drag("in_progress");
  await vi.waitFor(() =>
    expect(state.calls).toEqual([
      { label: "status", input: { id: "task", status: "in_progress" } },
    ]),
  );

  // The mocked command does not move the card, so a second drag still starts
  // from the card in its todo column and must reach In review, then Done.
  state.calls = [];
  await drag("in_review");
  await vi.waitFor(() =>
    expect(state.calls).toEqual([{ label: "status", input: { id: "task", status: "in_review" } }]),
  );

  state.calls = [];
  await screen.getByRole("button", { name: /Closed/ }).click();
  const closed = screen
    .getByText("Closed", { exact: true })
    .element()
    .closest("[data-slot='collapsible']");
  const card = screen.getByRole("button", { name: /Draft/ }).element();
  const dataTransfer = new DataTransfer();
  await act(async () => {
    card.dispatchEvent(
      new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer }),
    );
    closed?.dispatchEvent(
      new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer }),
    );
    // oxlint-disable-next-line t3code/no-real-time-wait-in-tests, t3code/no-frame-waits-in-browser-tests -- one macrotask lets React commit the drag state before drop; the assertion itself is event-driven via vi.waitFor
    await new Promise((resolve) => setTimeout(resolve, 0));
    closed?.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer }));
  });
  await vi.waitFor(() =>
    expect(state.calls).toEqual([{ label: "status", input: { id: "task", status: "done" } }]),
  );
});

it("does not start a drag that would not change the status", async () => {
  setup([makeTask("task", "Draft", "todo")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  const column = document.querySelector('[data-task-column="todo"]');
  const card = screen.getByRole("button", { name: /Draft/ }).element();
  const dataTransfer = new DataTransfer();
  await act(async () => {
    card.dispatchEvent(
      new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer }),
    );
    column?.dispatchEvent(
      new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer }),
    );
    // oxlint-disable-next-line t3code/no-real-time-wait-in-tests, t3code/no-frame-waits-in-browser-tests -- one macrotask lets React commit the drag state before drop
    await new Promise((resolve) => setTimeout(resolve, 0));
    column?.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer }));
  });

  expect(state.calls).toEqual([]);
});

it("does not accept a drop on the Blocked column, which needs a reason", async () => {
  setup([makeTask("task", "Draft", "todo")]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  const column = document.querySelector('[data-task-column="blocked"]');
  const card = screen.getByRole("button", { name: /Draft/ }).element();
  const dataTransfer = new DataTransfer();
  await act(async () => {
    card.dispatchEvent(
      new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer }),
    );
    column?.dispatchEvent(
      new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer }),
    );
    // oxlint-disable-next-line t3code/no-real-time-wait-in-tests, t3code/no-frame-waits-in-browser-tests -- one macrotask lets React commit the drag state before drop
    await new Promise((resolve) => setTimeout(resolve, 0));
    column?.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer }));
  });

  expect(state.calls).toEqual([]);
});

it("translates the update kind in the edit dialog", async () => {
  setup([
    {
      ...makeTask("task", "Draft", "todo"),
      updates: [
        {
          id: "update",
          at: "2026-01-01T00:00:00.000Z",
          actor: { type: "user" },
          kind: "assignment",
          message: "Assigned.",
        },
      ],
    } as unknown as Task,
  ]);
  await using screen = await render(
    <ToastProvider timeout={0}>
      <ProjectTasksPage />
    </ToastProvider>,
  );

  await screen.getByText("Draft").click();
  const dialog = page.getByRole("dialog", { name: "Edit task" });
  await expect.element(dialog).toBeVisible();
  await expect.element(dialog.getByText(/^Assignment/)).toBeVisible();
});
