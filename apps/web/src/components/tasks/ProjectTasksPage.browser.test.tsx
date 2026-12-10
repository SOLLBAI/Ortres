import "~/index.css";
import { RegistryContext } from "@effect/atom-react";
import { TaskError, type Task } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";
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
  await expect.element(dialog.getByRole("button", { name: "In review" })).not.toBeInTheDocument();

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

it("saves only an edited title and keeps a status and assignee an agent set under the open dialog", async () => {
  const open = makeTask("task", "Draft", "todo");
  setup([open]);
  const registry = AtomRegistry.make();
  try {
    await using screen = await render(
      <RegistryContext.Provider value={registry}>
        <ToastProvider timeout={0}>
          <ProjectTasksPage />
        </ToastProvider>
      </RegistryContext.Provider>,
    );

    await screen.getByText("Draft").click();
    const dialog = page.getByRole("dialog", { name: "Edit task" });
    await expect.element(dialog).toBeVisible();

    // An agent claims the task while the dialog is open; the form still shows To do.
    await act(() =>
      registry.set(
        state.tasks as never,
        AsyncResult.success({
          tasks: [{ ...open, status: "in_progress", assignedAgent: "Kilo Code 1" }],
        }) as never,
      ),
    );

    const title = dialog.getByRole("textbox", { name: "Task title" });
    await userEvent.clear(title);
    await userEvent.type(title, "Final draft");
    await dialog.getByRole("button", { name: "Save changes" }).click();

    await vi.waitFor(() =>
      expect(state.calls).toEqual([
        { label: "update", input: { id: "task", title: "Final draft" } },
      ]),
    );
  } finally {
    registry.dispose();
  }
});
