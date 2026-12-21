import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import {
  DONE_COLLAPSE_THRESHOLD,
  TeamTasksPanel,
  displayStatus,
  isActiveTask,
} from "./TeamTasksPanel";
import type { BoardCard } from "./taskCards";
import type { WorkspaceTask } from "./types";
import { createAgent } from "./workspaceData";

const AT = "2026-01-01T10:00:00.000Z";

/** The user's own request: a task nobody handed out. */
function withoutAssigner({ assignedBy: _assignedBy, ...task }: WorkspaceTask): WorkspaceTask {
  return task;
}

/** The card titles in a board column, top to bottom. */
const titles = (name: string) =>
  page
    .getByRole("region", { name, exact: true })
    .getByRole("listitem")
    .all()
    .map((item) => item.element().querySelector("p")?.textContent);

it("shows the deputy's tasks as a board, filters them and folds answers", async () => {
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
          task("t5", two.id, "Run the migration", "failed"),
          withoutAssigner(task("t4", deputy.id, "The user's own request", "running")),
        ]}
        members={[deputy, two, three]}
        deputyName="1"
        onSendTask={onSendTask}
      />
    </div>,
  );

  await expect.element(page.getByText("1 of 4 tasks done")).toBeVisible();
  // All five columns, left to right, each with its count.
  const columns = [...screen.container.querySelectorAll("section[data-column]")].map((section) =>
    section.getAttribute("aria-label"),
  );
  expect(columns).toEqual(["To do", "Working", "Checking", "Needs you", "Done"]);
  expect(titles("To do")).toEqual(["Greet the user in Vietnamese"]);
  expect(titles("Working")).toEqual(["Review the landing page code"]);
  expect(titles("Checking")).toEqual([]);
  expect(titles("Needs you")).toEqual(["Run the migration"]);
  expect(titles("Done")).toEqual(["Answer 1+1 in the team chat with a one-line explanation"]);
  await expect
    .element(page.getByRole("region", { name: "Checking" }).getByText("Nothing to check yet"))
    .toBeVisible();
  await expect.element(page.getByText("The user's own request")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: "Send this task to 3" }));
  expect(onSendTask).toHaveBeenCalledWith(expect.objectContaining({ id: "t3" }));

  await userEvent.click(screen.getByRole("button", { name: "Show answer" }));
  await expect.element(page.getByRole("button", { name: "Show less" })).toBeVisible();

  // A filter keeps only the columns it has cards for.
  await userEvent.click(screen.getByRole("tab", { name: /Finished/ }));
  await expect.element(page.getByRole("region", { name: "To do" })).not.toBeInTheDocument();
  await expect.element(page.getByRole("region", { name: "Done" })).toBeVisible();
  await userEvent.click(screen.getByRole("tab", { name: /All/ }));

  await userEvent.click(screen.getByRole("button", { name: /@2/ }));
  await expect.element(page.getByText("Greet the user in Vietnamese")).not.toBeInTheDocument();
  await expect.element(page.getByText("Review the landing page code")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: /@2/ }));
});

it("gives each card a palette status dot: grey with no name in To do, pulsing with the name while running", async () => {
  const deputy = createAgent({ name: "Lead" });
  const worker = createAgent({ name: "Builder" });
  const base = {
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
  } as const;
  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={[
          {
            ...base,
            id: "open",
            agentId: deputy.id,
            title: "Nobody has this yet",
            status: "queued",
            queue: { groupId: "team-a", key: "open" },
          },
          {
            ...base,
            id: "run",
            agentId: worker.id,
            title: "#3749 Build the board",
            status: "running",
          },
          { ...base, id: "done", agentId: worker.id, title: "Shipped", status: "completed" },
        ]}
        members={[deputy, worker]}
        deputyName="Lead"
        managerId={deputy.id}
        onSendTask={vi.fn()}
      />
    </div>,
  );

  const card = (title: string) =>
    [...screen.container.querySelectorAll("li")].find((item) =>
      item.querySelector("p")?.textContent?.includes(title),
    )!;
  const dot = (title: string) => card(title).querySelector<HTMLElement>("[data-tone]")!;

  await expect.element(screen.getByText("Nobody has this yet")).toBeVisible();
  expect(dot("Nobody has this yet").dataset.tone).toBe("idle");
  expect(dot("Nobody has this yet").className).toContain("bg-muted-foreground/50");
  expect(dot("Nobody has this yet").className).not.toContain("animate-status-pulse");
  expect(card("Nobody has this yet").querySelector("[data-assignee]")).toBeNull();

  // Running: the info color, pulsing (reduced-motion safe), with the member's name.
  const running = dot("Build the board");
  expect(running.dataset.tone).toBe("running");
  expect(running.className).toContain("bg-info");
  expect(running.className).toContain("motion-safe:animate-status-pulse");
  expect(getComputedStyle(running).animationName).toBe("status-pulse");
  expect(card("Build the board").querySelector("[data-assignee]")?.textContent).toContain(
    "@Builder",
  );
  // The issue number leads the title.
  expect(card("Build the board").querySelector("p")?.textContent).toBe("#3749Build the board");

  // Done is green and still: never the running color.
  expect(dot("Shipped").dataset.tone).toBe("done");
  expect(dot("Shipped").className).toContain("bg-success");
  expect(dot("Shipped").className).not.toContain("animate-status-pulse");
});

it("shows a taken-over task as one card", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const three = createAgent({ name: "3" });
  const base = {
    progress: 0,
    startedAt: AT,
    result: "",
    assignedBy: deputy.id,
  } as const;
  await using _screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={[
          {
            ...base,
            id: "a",
            agentId: two.id,
            title: "Fix the build",
            status: "failed",
            finishedAt: AT,
          },
          {
            ...base,
            id: "b",
            agentId: three.id,
            title: "Fix the build (retry)",
            status: "running",
            finishedAt: null,
            supersedes: "a",
          },
        ]}
        members={[deputy, two, three]}
        deputyName="1"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  await expect.element(page.getByText("0 of 1 tasks done")).toBeVisible();
  expect(titles("Working")).toEqual(["Fix the build (retry)"]);
  expect(titles("Needs you")).toEqual([]);
});

it("shows the newest Done cards first and the rest on request", async () => {
  const deputy = createAgent({ name: "1" });
  const two = createAgent({ name: "2" });
  const done = Array.from({ length: DONE_COLLAPSE_THRESHOLD + 1 }, (_, index) => ({
    id: `d${index}`,
    agentId: two.id,
    title: `Done ${index}`,
    status: "completed" as const,
    progress: 100,
    startedAt: AT,
    finishedAt: new Date(Date.parse(AT) + index * 60_000).toISOString(),
    result: "",
    assignedBy: deputy.id,
  })) satisfies WorkspaceTask[];

  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel tasks={done} members={[deputy, two]} deputyName="1" onSendTask={vi.fn()} />
    </div>,
  );

  await expect.element(page.getByText(`Done ${done.length - 1}`)).toBeInTheDocument();
  expect(titles("Done")).toHaveLength(DONE_COLLAPSE_THRESHOLD);
  // The oldest one waits behind the button.
  await expect.element(page.getByText("Done 0", { exact: true })).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("button", { name: `Show all ${done.length}` }));
  await expect.element(page.getByText("Done 0", { exact: true })).toBeInTheDocument();
  expect(titles("Done")).toHaveLength(done.length);
});

it("counts a held stopped run as Stopped, not Active, and puts it under Needs you", async () => {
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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

  // Only the two live runs count as Active; the held ones wait under Needs you.
  await expect.element(page.getByRole("tab", { name: /All 5/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Queue 0/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Active 2/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Stopped 2/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Finished 1/ })).toBeVisible();
  expect([...titles("Needs you")].sort()).toEqual(["Held one", "Held two"]);
  expect(titles("Working")).toEqual(["Live one", "Live two"]);

  await userEvent.click(screen.getByRole("tab", { name: /Stopped/ }));
  await expect.element(page.getByText("Held one")).toBeVisible();
  await expect.element(page.getByText("Held two")).toBeVisible();
  await expect.element(page.getByText("Live one")).not.toBeInTheDocument();
  await expect.element(page.getByText("Done one")).not.toBeInTheDocument();

  await userEvent.click(screen.getByRole("tab", { name: /Active/ }));
  await expect.element(page.getByText("Live one")).toBeVisible();
  await expect.element(page.getByText("Held one")).not.toBeInTheDocument();
  await expect.element(page.getByRole("region", { name: "Needs you" })).not.toBeInTheDocument();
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
  await expect.element(screen.getByRole("region", { name: "Needs you" })).toBeVisible();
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
  expect(titles("Done")).toEqual(["Done newer", "Done older"]);
  expect(titles("Needs you")).toEqual(["Failed newer", "Failed older"]);

  // Stopped work has its own tab and is not part of the Finished filter.
  await expect.element(page.getByRole("tab", { name: /Stopped 2/ })).toBeVisible();
  await userEvent.click(screen.getByRole("tab", { name: /Stopped/ }));
  expect(titles("Needs you")).toEqual(["Stopped newer", "Stopped older"]);
  expect(titles("Done")).toEqual([]);

  // Under All, Needs you holds stopped and failed work, newest first.
  await userEvent.click(screen.getByRole("tab", { name: /All/ }));
  expect(titles("Needs you")).toEqual([
    "Failed newer",
    "Stopped newer",
    "Failed older",
    "Stopped older",
  ]);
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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
    <div className="flex h-[640px] w-[1200px] flex-col">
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

it("puts a card where the team chat moved it, once, with its number and parent", async () => {
  const lead = createAgent({ name: "Lead" });
  const dev = createAgent({ name: "Dev" });
  const reviewer = createAgent({ name: "Reviewer" });
  const base = {
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
  };
  const fix: WorkspaceTask = {
    ...base,
    id: "fix",
    agentId: dev.id,
    title: "Fix the login",
    status: "completed",
    finishedAt: AT,
    assignedBy: lead.id,
    card: 2,
    cardParent: 1,
  };
  const review: WorkspaceTask = {
    ...base,
    id: "review",
    agentId: reviewer.id,
    title: "Review card #2",
    status: "running",
    assignedBy: dev.id,
    card: 2,
    cardParent: 1,
  };
  const cards = new Map<number, BoardCard>([
    [1, { number: 1, title: "Login polish", stage: "checking", children: [2] }],
    [
      2,
      {
        number: 2,
        title: "Fix the login",
        stage: "checking",
        task: review,
        reviewerId: reviewer.id,
        parent: 1,
        children: [],
      },
    ],
  ]);

  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={[fix, review]}
        cards={cards}
        members={[lead, dev, reviewer]}
        deputyName="Lead"
        onSendTask={vi.fn()}
      />
    </div>,
  );

  await expect
    .element(page.getByRole("region", { name: "Checking", exact: true }).getByRole("listitem"))
    .toBeVisible();
  const checking = screen.container.querySelector('section[data-column="checking"]');
  const text = checking?.textContent ?? "";
  expect(text).toContain("#2Fix the login");
  expect(text).toContain("@Reviewer");
  expect(titles("Checking")).toEqual(["↳ #1 Login polish"]);
  expect(titles("Done")).toEqual([]);
  await expect.element(page.getByText("#2", { exact: true })).toBeVisible();
});

it("shows an empty team's board with its five columns and how cards get on it", async () => {
  const lead = createAgent({ name: "Lead" });
  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel tasks={[]} members={[lead]} deputyName="Lead" onSendTask={vi.fn()} />
    </div>,
  );
  await expect
    .element(page.getByText("No cards yet. @Lead puts work in To do, then hands it to a member."))
    .toBeVisible();
  expect(screen.container.querySelectorAll("section[data-column]")).toHaveLength(5);
});
