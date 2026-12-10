import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { TeamTasksPanel } from "./TeamTasksPanel";
import type { WorkspaceTask } from "./types";
import { createAgent } from "./workspaceData";

const AT = "2026-01-01T10:00:00.000Z";

/** The user's own request: a task nobody handed out. */
function withoutAssigner({ assignedBy: _assignedBy, ...task }: WorkspaceTask): WorkspaceTask {
  return task;
}

it("groups the deputy's tasks by status, filters them and folds answers", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const three = createAgent({ name: "3" });
  const task = (
    id: string,
    agentId: string,
    title: string,
    status: WorkspaceTask["status"],
    result = "",
  ) =>
    ({
      id,
      agentId,
      title,
      status,
      progress: status === "completed" ? 100 : 0,
      startedAt: AT,
      finishedAt: status === "completed" || status === "failed" ? AT : null,
      result,
      assignedBy: deputy.id,
    }) satisfies WorkspaceTask;
  const onSendTask = vi.fn();

  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[
          task(
            "t1",
            three.id,
            "Answer 1+1 in the team chat with a one-line explanation",
            "completed",
            "1 + 1 = 2.\nAdding one to one gives two.",
          ),
          task("t2", two.id, "Review the landing page code", "running"),
          task("t3", three.id, "Greet the user in Vietnamese", "queued"),
          withoutAssigner(task("t4", deputy.id, "The user's own request", "running")),
        ]}
        members={[deputy, two, three]}
        deputyName="1"
        onSendTask={onSendTask}
      />
    </div>,
  );

  await expect.element(page.getByText("1 of 3 tasks done")).toBeVisible();
  await expect.element(page.getByRole("region", { name: "In progress" })).toBeVisible();
  await expect.element(page.getByRole("region", { name: "Waiting" })).toBeVisible();
  await expect.element(page.getByRole("region", { name: "Done" })).toBeVisible();
  await expect.element(page.getByText("The user's own request")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Send this task to 3" }));
  expect(onSendTask).toHaveBeenCalledWith(expect.objectContaining({ id: "t3" }));

  await userEvent.click(screen.getByRole("button", { name: "Show answer" }));
  await expect.element(page.getByRole("button", { name: "Show less" })).toBeVisible();

  await userEvent.click(screen.getByRole("tab", { name: /Finished/ }));
  await expect.element(page.getByRole("region", { name: "Waiting" })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("tab", { name: /All/ }));

  await userEvent.click(screen.getByRole("button", { name: /@2/ }));
  await expect.element(page.getByText("Greet the user in Vietnamese")).not.toBeInTheDocument();
  await expect.element(page.getByText("Review the landing page code")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: /@2/ }));
});

it("shows the Finished tab in full and lists ended work newest first", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const finished = (
    id: string,
    title: string,
    status: WorkspaceTask["status"],
    finishedAt: string,
  ) =>
    ({
      id,
      agentId: two.id,
      title,
      status,
      progress: status === "completed" ? 100 : 0,
      startedAt: "2026-01-01T09:00:00.000Z",
      finishedAt,
      result: "",
      assignedBy: deputy.id,
    }) satisfies WorkspaceTask;

  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[
          finished("d1", "Done older", "completed", "2026-01-01T10:00:00.000Z"),
          finished("d2", "Done newer", "completed", "2026-01-01T13:00:00.000Z"),
          finished("f1", "Failed older", "failed", "2026-01-01T09:30:00.000Z"),
          finished("f2", "Failed newer", "failed", "2026-01-01T12:00:00.000Z"),
          finished("s1", "Stopped older", "stopped", "2026-01-01T09:15:00.000Z"),
          finished("s2", "Stopped newer", "stopped", "2026-01-01T11:00:00.000Z"),
        ]}
        members={[deputy, two]}
        deputyName="1"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  await expect.element(page.getByRole("tab", { name: /Finished/ })).toBeVisible();
  const tab = screen.getByRole("tab", { name: /Finished/ });
  const label = tab.element().querySelector("span");
  // A cut label reports a wider scroll box than its visible box.
  expect(label!.scrollWidth).toBeLessThanOrEqual(label!.clientWidth);

  await userEvent.click(tab);
  const titles = (name: string) =>
    page
      .getByRole("region", { name })
      .getByRole("listitem")
      .all()
      .map((item) => item.element().querySelector("p")?.textContent);
  expect(titles("Done")).toEqual(["Done newer", "Done older"]);
  expect(titles("Failed")).toEqual(["Failed newer", "Failed older"]);

  // Stopped work is not part of the Finished filter; it still reads newest first under All.
  await userEvent.click(screen.getByRole("tab", { name: /All/ }));
  expect(titles("Stopped")).toEqual(["Stopped newer", "Stopped older"]);
});

it("has a Queue tab that lists waiting work in dispatch order and lets the user edit it", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const three = createAgent({ name: "3" });
  const base = {
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
  } as const;
  const onQueueOps = vi.fn();
  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[
          {
            ...base,
            id: "q1",
            agentId: deputy.id,
            title: "Write the API",
            status: "queued",
            queue: { groupId: "team-a", key: "api" },
          },
          {
            ...base,
            id: "q2",
            agentId: deputy.id,
            title: "Fix the login bug",
            status: "queued",
            queue: { groupId: "team-a", key: "hot", urgent: true },
          },
          {
            ...base,
            id: "r1",
            agentId: two.id,
            title: "Working now",
            status: "running",
          },
        ]}
        members={[deputy, two, three]}
        deputyName="1"
        managerId={deputy.id}
        onSendTask={vi.fn()}
        onQueueOps={onQueueOps}
      />
    </div>,
  );

  await userEvent.click(screen.getByRole("tab", { name: /Queue/ }));
  await expect.element(screen.getByText("Fix the login bug")).toBeVisible();
  await expect.element(screen.getByText("Write the API")).toBeVisible();
  await expect.element(screen.getByText("Working now")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Make hot urgent" }));
  expect(onQueueOps).toHaveBeenCalledWith([{ kind: "edit", key: "hot", urgent: false }]);

  await userEvent.type(screen.getByLabelText("Queue task"), "Ship the release notes");
  await userEvent.click(screen.getByRole("button", { name: "Add" }));
  expect(onQueueOps).toHaveBeenCalledWith([
    expect.objectContaining({
      kind: "add",
      key: "ship-the-release-notes",
      task: "Ship the release notes",
    }),
  ]);
});
