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

it("sends a queued task to the member it is for, not the first in the list", async () => {
  const deputy = createAgent({ name: "1" });
  const first = createAgent({ name: "A" });
  const target = createAgent({ name: "B" });
  const onQueueOps = vi.fn();
  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[
          {
            id: "q1",
            agentId: deputy.id,
            title: "Review the payment flow",
            status: "queued",
            progress: 0,
            startedAt: AT,
            finishedAt: null,
            result: "",
            assignedBy: deputy.id,
            queue: { groupId: "team-a", key: "pay", pool: [target.id] },
          },
        ]}
        members={[first, target]}
        deputyName="1"
        managerId={deputy.id}
        onSendTask={vi.fn()}
        onQueueOps={onQueueOps}
      />
    </div>,
  );

  await userEvent.click(screen.getByRole("tab", { name: /Queue/ }));

  expect((screen.getByLabelText("Send pay now to").element() as HTMLSelectElement).value).toBe(
    target.id,
  );
  await userEvent.click(screen.getByRole("button", { name: "Send pay now" }));
  expect(onQueueOps).toHaveBeenCalledWith([{ kind: "send", key: "pay", to: target.name }]);
});

it("defaults an open task's Send now to the first idle member", async () => {
  const deputy = createAgent({ name: "1" });
  const idle = createAgent({ name: "A" });
  const busy = createAgent({ name: "B", status: "running" });
  const onQueueOps = vi.fn();
  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[
          {
            id: "q1",
            agentId: deputy.id,
            title: "Write the API",
            status: "queued",
            progress: 0,
            startedAt: AT,
            finishedAt: null,
            result: "",
            assignedBy: deputy.id,
            queue: { groupId: "team-a", key: "api" },
          },
        ]}
        members={[busy, idle]}
        deputyName="1"
        managerId={deputy.id}
        onSendTask={vi.fn()}
        onQueueOps={onQueueOps}
      />
    </div>,
  );

  await userEvent.click(screen.getByRole("tab", { name: /Queue/ }));

  expect((screen.getByLabelText("Send api now to").element() as HTMLSelectElement).value).toBe(
    idle.id,
  );
  await userEvent.click(screen.getByRole("button", { name: "Send api now" }));
  expect(onQueueOps).toHaveBeenCalledWith([{ kind: "send", key: "api", to: idle.name }]);
});
