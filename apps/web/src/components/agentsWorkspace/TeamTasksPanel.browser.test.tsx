import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import {
  DONE_COLLAPSE_THRESHOLD,
  TeamTasksPanel,
  displayStatus,
  isActiveTask,
  readCollapsedSections,
  writeCollapsedSections,
} from "./TeamTasksPanel";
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

it("collapses and expands a status section, keeps its count visible and remembers the choice", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const task = (id: string, title: string, status: WorkspaceTask["status"]) =>
    ({
      id,
      agentId: two.id,
      title,
      status,
      progress: 0,
      startedAt: AT,
      finishedAt: status === "completed" || status === "failed" ? AT : null,
      result: "",
      assignedBy: deputy.id,
    }) satisfies WorkspaceTask;
  const tasks = [
    task("r1", "Running work", "running"),
    task("q1", "Waiting work", "queued"),
    task("d1", "Finished work", "completed"),
  ];
  const header = (name: string) => page.getByRole("button", { name: new RegExp(name) });

  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        teamId="team-collapse"
        tasks={tasks}
        members={[deputy, two]}
        deputyName="1"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  // Sections start open; the header is a real button reporting its state.
  await expect.element(header("In progress")).toHaveAttribute("aria-expanded", "true");
  await expect.element(page.getByText("Running work")).toBeVisible();

  await userEvent.click(header("In progress"));
  await expect.element(header("In progress")).toHaveAttribute("aria-expanded", "false");
  // The count stays visible while the tasks disappear.
  await expect.element(header("In progress 1")).toBeVisible();
  await expect.element(page.getByText("Running work")).not.toBeInTheDocument();
  expect(window.localStorage.getItem("ortres.team-tasks.sections:team-collapse")).toContain(
    "running",
  );

  // The choice survives a filter change and back.
  await userEvent.click(screen.getByRole("tab", { name: /Active/ }));
  await expect.element(header("In progress")).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(screen.getByRole("tab", { name: /All/ }));
  await expect.element(header("In progress")).toHaveAttribute("aria-expanded", "false");

  await userEvent.click(header("In progress"));
  await expect.element(header("In progress")).toHaveAttribute("aria-expanded", "true");
  await expect.element(page.getByText("Running work")).toBeVisible();
});

it("starts a large Done section collapsed and remembers expanding it", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const done = Array.from({ length: DONE_COLLAPSE_THRESHOLD + 1 }, (_, index) => ({
    id: `d${index}`,
    agentId: two.id,
    title: `Done ${index}`,
    status: "completed" as const,
    progress: 100,
    startedAt: AT,
    finishedAt: AT,
    result: "",
    assignedBy: deputy.id,
  })) satisfies WorkspaceTask[];
  const running: WorkspaceTask = {
    id: "r1",
    agentId: two.id,
    title: "Live work",
    status: "running",
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
  };

  await using _screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        teamId="team-done-default"
        tasks={[running, ...done]}
        members={[deputy, two]}
        deputyName="1"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  const doneHeader = page.getByRole("button", { name: new RegExp(`Done ${done.length}`) });
  await expect.element(doneHeader).toHaveAttribute("aria-expanded", "false");
  await expect.element(doneHeader).toBeVisible();
  await expect.element(page.getByText("Done 0")).not.toBeInTheDocument();
  // In progress still starts open.
  await expect.element(page.getByText("Live work")).toBeVisible();

  await userEvent.click(doneHeader);
  await expect.element(doneHeader).toHaveAttribute("aria-expanded", "true");
  await expect.element(page.getByText("Done 0")).toBeVisible();
});

it("counts a held stopped run as Stopped, not Active", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const three = createAgent({ name: "3" });
  const task = (id: string, agentId: string, title: string, status: WorkspaceTask["status"]) =>
    ({
      id,
      agentId,
      title,
      status,
      progress: 0,
      startedAt: AT,
      finishedAt: null,
      result: "",
      assignedBy: deputy.id,
    }) satisfies WorkspaceTask;
  const tasks = [
    task("live1", two.id, "Live one", "running"),
    task("live2", three.id, "Live two", "running"),
    task("held1", two.id, "Held one", "running"),
    task("held2", three.id, "Held two", "running"),
    task("done1", two.id, "Done one", "completed"),
  ];

  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        teamId="team-active-count"
        stoppedTaskIds={new Set(["held1", "held2"])}
        tasks={tasks}
        members={[deputy, two, three]}
        deputyName="1"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  // Only the two live runs count as Active; the held ones show under Stopped.
  await expect.element(page.getByRole("tab", { name: /All 5/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Queue 0/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Active 2/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Stopped 2/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Finished 1/ })).toBeVisible();
  await expect.element(page.getByRole("region", { name: "Stopped" })).toBeVisible();
  await expect.element(page.getByText("Held one")).toBeVisible();
  await expect.element(page.getByText("Held two")).toBeVisible();
  await expect.element(page.getByText("Live one")).toBeVisible();

  await userEvent.click(screen.getByRole("tab", { name: /Stopped/ }));
  await expect.element(page.getByText("Held one")).toBeVisible();
  await expect.element(page.getByText("Held two")).toBeVisible();
  await expect.element(page.getByText("Live one")).not.toBeInTheDocument();
  await expect.element(page.getByText("Done one")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("tab", { name: /Active/ }));
  await expect.element(page.getByText("Live one")).toBeVisible();
  await expect.element(page.getByText("Held one")).not.toBeInTheDocument();
  await expect.element(page.getByRole("region", { name: "Stopped" })).not.toBeInTheDocument();
});

it("maps held running tasks to stopped for display and activity", () => {
  const running: WorkspaceTask = {
    id: "held",
    agentId: "a",
    title: "Held",
    status: "running",
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: "m",
  };
  const stopped = new Set(["held"]);
  expect(displayStatus(running, stopped)).toBe("stopped");
  expect(isActiveTask(running, stopped)).toBe(false);
  expect(displayStatus(running, new Set())).toBe("running");
  expect(isActiveTask(running, new Set())).toBe(true);
  const done: WorkspaceTask = { ...running, id: "done", status: "completed" };
  expect(displayStatus(done, new Set(["done"]))).toBe("completed");
  expect(isActiveTask(done, new Set(["done"]))).toBe(false);
});

it("stores collapsed sections per team and ignores junk", () => {
  const items = new Map<string, string>();
  const storage = {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
  };
  writeCollapsedSections(storage, "team-a", new Set(["running", "completed"]));
  expect([...readCollapsedSections(storage, "team-a")].sort()).toEqual(["completed", "running"]);
  expect(readCollapsedSections(storage, "team-b").size).toBe(0);
  items.set("ortres.team-tasks.sections:team-a", JSON.stringify(["bogus", 3]));
  expect(readCollapsedSections(storage, "team-a").size).toBe(0);
  items.set("ortres.team-tasks.sections:team-a", "not json");
  expect(readCollapsedSections(storage, "team-a").size).toBe(0);
  expect(readCollapsedSections(null, "team-a").size).toBe(0);
  // A choice saved before the Ortres rename still applies until the new key is written.
  items.set("nexus.team-tasks.sections:team-old", JSON.stringify(["failed"]));
  expect([...readCollapsedSections(storage, "team-old")]).toEqual(["failed"]);
  writeCollapsedSections(storage, "team-old", new Set());
  expect(readCollapsedSections(storage, "team-old").size).toBe(0);
});

it("counts only running tasks as Active, not a run stopped for Continue", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const base = {
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
  } as const;
  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[
          { ...base, id: "t1", agentId: two.id, title: "Still running work", status: "running" },
          {
            ...base,
            id: "t2",
            agentId: two.id,
            title: "Stopped work waiting for Continue",
            status: "stopped",
            workSoFar: "half done",
          },
        ]}
        members={[deputy, two]}
        deputyName="1"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  await expect.element(screen.getByRole("tab", { name: "Active 1" })).toBeVisible();
  await expect.element(screen.getByRole("tab", { name: "Stopped 1" })).toBeVisible();
  await expect.element(screen.getByRole("region", { name: "Stopped" })).toBeVisible();
  await userEvent.click(screen.getByRole("tab", { name: /Stopped/ }));
  await expect.element(screen.getByText("Stopped work waiting for Continue")).toBeVisible();
  await expect.element(screen.getByText("Still running work")).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("tab", { name: /Active/ }));
  await expect.element(screen.getByText("Still running work")).toBeVisible();
  await expect
    .element(screen.getByText("Stopped work waiting for Continue"))
    .not.toBeInTheDocument();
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

  // Stopped work has its own tab and is not part of the Finished filter.
  await expect.element(page.getByRole("tab", { name: /Stopped 2/ })).toBeVisible();
  await userEvent.click(screen.getByRole("tab", { name: /Stopped/ }));
  expect(titles("Stopped")).toEqual(["Stopped newer", "Stopped older"]);
  expect(titles("Done")).toEqual([]);
  expect(titles("Failed")).toEqual([]);

  // It still reads newest first under All.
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

it("uses a duty-cycled, reduced-motion-safe spinner for running tasks", async () => {
  const member = createAgent({ name: "Member" });
  const running: WorkspaceTask = {
    id: "running-animation",
    agentId: member.id,
    title: "Running animation",
    status: "running",
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: member.id,
  };

  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[running]}
        members={[member]}
        deputyName={member.name}
        onSendTask={vi.fn()}
      />
    </div>,
  );

  await expect.element(screen.getByText("Running animation")).toBeVisible();
  const icon = screen.container.querySelector('section[aria-label="In progress"] li svg');
  const classes = icon?.getAttribute("class")?.split(/\s+/) ?? [];
  expect(classes).toContain("motion-safe:animate-status-spin");
  expect(classes).toContain("motion-reduce:animate-none");
  expect(classes).not.toContain("animate-spin");
  expect(getComputedStyle(icon!).animationName).toBe("status-spin");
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

it("offers Mark done for running and stopped tasks when writable", async () => {
  const member = createAgent({ name: "ReviewPR" });
  const makeTask = (
    id: string,
    title: string,
    status: WorkspaceTask["status"],
    result = "",
  ): WorkspaceTask => ({
    id,
    agentId: member.id,
    title,
    status,
    progress: status === "completed" ? 100 : 0,
    startedAt: AT,
    finishedAt: status === "completed" || status === "stopped" ? AT : null,
    result,
    assignedBy: member.id,
  });
  const running = makeTask("t-run", "Running review", "running");
  const stopped = makeTask("t-stop", "Stopped review", "stopped");
  const completed = makeTask("t-done", "Done review", "completed", "LGTM");
  const onCompleteTask = vi.fn();

  await using screen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[running, stopped, completed]}
        members={[member]}
        deputyName={member.name}
        onSendTask={vi.fn()}
        onCompleteTask={onCompleteTask}
      />
    </div>,
  );

  const buttons = screen.getByRole("button", { name: "Mark task as done" }).all();
  expect(buttons).toHaveLength(2);
  await userEvent.click(buttons[0]!);
  expect(onCompleteTask).toHaveBeenCalledWith(running);
  await userEvent.click(buttons[1]!);
  expect(onCompleteTask).toHaveBeenCalledWith(stopped);

  await using readOnlyScreen = await render(
    <div className="flex h-[640px] w-[760px] flex-col">
      <TeamTasksPanel
        tasks={[running, stopped]}
        members={[member]}
        deputyName={member.name}
        onSendTask={vi.fn()}
        onCompleteTask={onCompleteTask}
        readOnly
      />
    </div>,
  );
  expect(readOnlyScreen.getByRole("button", { name: "Mark task as done" }).all()).toHaveLength(0);
});
