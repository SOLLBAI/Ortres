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
import { type BoardCard, boardCards } from "./taskCards";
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

it("shows the deputy's tasks as a board, with card actions in a menu, and folds answers", async () => {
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

  // The board has no filter tabs: the columns are the filter.
  expect(screen.container.querySelector('[role="tab"]')).toBeNull();
  // A To do card keeps its buttons in its menu.
  await expect
    .element(screen.getByRole("button", { name: "Send this task to 3" }))
    .not.toBeInTheDocument();
  await userEvent.click(
    screen.getByRole("button", { name: "Actions for Greet the user in Vietnamese" }),
  );
  await userEvent.click(page.getByRole("menuitem", { name: "Send this task to 3" }));
  expect(onSendTask).toHaveBeenCalledWith(expect.objectContaining({ id: "t3" }));

  await userEvent.click(screen.getByRole("button", { name: "Show answer" }));
  await expect.element(page.getByRole("button", { name: "Show less" })).toBeVisible();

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
    "Builder",
  );
  // The name is followed by what they are doing, in the running color; no timer.
  expect(card("Build the board").textContent).toContain("working");
  // The issue number leads the title.
  expect(card("Build the board").querySelector("p")?.textContent).toBe("#3749Build the board");

  // Done is green and still: never the running color.
  expect(dot("Shipped").dataset.tone).toBe("done");
  expect(dot("Shipped").className).toContain("bg-success");
  expect(dot("Shipped").className).not.toContain("animate-status-pulse");
});

it("numbers To do, says why a card waits, and reorders by dragging or from the menu", async () => {
  const deputy = createAgent({ name: "Lead" });
  const two = createAgent({ name: "Two" });
  const tasks = ["a", "b", "c"].map((key, index) => ({
    id: key,
    agentId: deputy.id,
    title: `Card ${key}`,
    status: "queued" as const,
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
    card: index + 20,
    queue: { groupId: "team", key, ...(key === "a" ? { pool: [two.id] } : {}) },
  }));
  const onQueueOps = vi.fn();
  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={tasks}
        waits={
          new Map([
            ["a", { kind: "busy", names: ["Two"] }],
            ["c", { kind: "after", tasks: ["#21"] }],
          ])
        }
        members={[deputy, two]}
        deputyName="Lead"
        managerId={deputy.id}
        onSendTask={vi.fn()}
        onQueueOps={onQueueOps}
      />
    </div>,
  );
  await expect.element(screen.getByText("Waiting: Two busy")).toBeVisible();
  await expect.element(screen.getByText("Waiting: #21 must finish first")).toBeVisible();
  const places = [...screen.container.querySelectorAll("[data-place]")];
  expect(places.map((place) => place.textContent)).toEqual(["1", "2", "3"]);

  const middle = (text: string) => {
    const box = screen.getByText(text).element().getBoundingClientRect();
    return { clientX: box.x + box.width / 2, clientY: box.y + box.height / 2 };
  };
  const send = (type: string, target: EventTarget, at: { clientX: number; clientY: number }) =>
    target.dispatchEvent(
      new PointerEvent(type, { bubbles: true, isPrimary: true, button: 0, buttons: 1, ...at }),
    );
  const from = middle("Card c");
  const to = middle("Card a");
  const card = screen.getByText("Card c").element();
  send("pointerdown", card, from);
  send("pointermove", document, { ...from, clientY: from.clientY - 10 });
  await vi.waitFor(() => expect(card.closest("li")?.className).toContain("cursor-grabbing"));
  send("pointermove", document, to);
  // The card it goes above has moved down to make room.
  await vi.waitFor(() => {
    send("pointermove", document, to);
    const style = screen.getByText("Card a").element().closest("li")?.style.transform;
    expect(style).toMatch(/translate3d\(0px, [1-9]/);
  });
  send("pointerup", document, to);
  await vi.waitFor(() =>
    expect(onQueueOps).toHaveBeenLastCalledWith([{ kind: "reorder", key: "c", position: 1 }]),
  );

  await userEvent.click(screen.getByRole("button", { name: "Actions for Card a" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Move a down" }));
  expect(onQueueOps).toHaveBeenLastCalledWith([{ kind: "reorder", key: "a", position: 2 }]);
});

it("keeps a cancelled card in Working, stopping then stopped, and can remove it", async () => {
  const deputy = createAgent({ name: "Lead" });
  const two = createAgent({ name: "Two" });
  const base = {
    agentId: two.id,
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
    cancelled: true,
  };
  const onQueueOps = vi.fn();
  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={[
          { ...base, id: "going", title: "Still going", status: "running", card: 1, returning: {} },
          { ...base, id: "ended", title: "Ended", status: "stopped", card: 2 },
        ]}
        stoppedTaskIds={new Set(["going"])}
        members={[deputy, two]}
        deputyName="Lead"
        managerId={deputy.id}
        onSendTask={vi.fn()}
        onQueueOps={onQueueOps}
      />
    </div>,
  );
  await expect.element(screen.getByText("Goes to To do once the run has stopped")).toBeVisible();
  await expect.element(screen.getByText("stopping", { exact: true })).toBeVisible();
  await expect.element(screen.getByText("stopped", { exact: true })).toBeVisible();
  expect(titles("Working")).toEqual(["Still going", "Ended"]);
  expect(titles("Needs you")).toEqual([]);

  await userEvent.click(screen.getByRole("button", { name: "Actions for Ended" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Remove this card from the board" }));
  expect(onQueueOps).toHaveBeenCalledWith([{ kind: "remove", key: "card #2" }]);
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

it("puts a held stopped run under Needs you, not Working", async () => {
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

  // Only the two live runs are Working; the held ones wait under Needs you.
  await expect.element(screen.getByText("Held one")).toBeVisible();
  expect([...titles("Needs you")].sort()).toEqual(["Held one", "Held two"]);
  expect(titles("Working")).toEqual(["Live one", "Live two"]);
  expect(titles("Done")).toEqual(["Done one"]);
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

it("puts a run stopped for Continue under Needs you with what it did so far", async () => {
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

  await expect.element(screen.getByText("Stopped work waiting for Continue")).toBeVisible();
  expect(titles("Working")).toEqual(["Still running work"]);
  expect(titles("Needs you")).toEqual(["Stopped work waiting for Continue"]);
  await expect.element(screen.getByRole("button", { name: "Show work so far" })).toBeVisible();
});

it("lists ended work newest first", async () => {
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

  await expect.element(screen.getByText("Done newer")).toBeVisible();
  expect(titles("Done")).toEqual(["Done newer", "Done older"]);
  // Needs you holds stopped and failed work, newest first.
  expect(titles("Needs you")).toEqual([
    "Failed newer",
    "Stopped newer",
    "Failed older",
    "Stopped older",
  ]);
});

it("lists waiting work in To do in dispatch order and lets the user add and edit cards", async () => {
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
            id: "q2",
            agentId: deputy.id,
            title: "Fix the login bug",
            status: "queued",
            queue: { groupId: "team-a", key: "hot", urgent: true },
          },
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

  await expect.element(screen.getByText("Fix the login bug")).toBeVisible();
  expect(titles("To do")).toEqual(["Fix the login bug", "Write the API"]);
  expect(titles("Working")).toEqual(["Working now"]);

  await userEvent.click(screen.getByRole("button", { name: "Actions for Fix the login bug" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Make hot urgent" }));
  expect(onQueueOps).toHaveBeenCalledWith([{ kind: "edit", key: "hot", urgent: false }]);

  await expect.element(screen.getByLabelText("Queue task")).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Add card" }));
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

it("lists the member a card is for first under Send now, then idle members", async () => {
  const deputy = createAgent({ name: "1" });
  const busy = createAgent({ name: "A", status: "running" });
  const idle = createAgent({ name: "B" });
  const target = createAgent({ name: "C", status: "running" });
  const onQueueOps = vi.fn();
  const queued = (
    id: string,
    title: string,
    queue: NonNullable<WorkspaceTask["queue"]>,
  ): WorkspaceTask => ({
    id,
    agentId: deputy.id,
    title,
    status: "queued",
    progress: 0,
    startedAt: AT,
    finishedAt: null,
    result: "",
    assignedBy: deputy.id,
    queue,
  });
  await using screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={[
          queued("q1", "Review the payment flow", {
            groupId: "team-a",
            key: "pay",
            pool: [target.id],
          }),
          queued("q2", "Write the API", { groupId: "team-a", key: "api", manual: true }),
        ]}
        members={[busy, idle, target]}
        deputyName="1"
        managerId={deputy.id}
        onSendTask={vi.fn()}
        onQueueOps={onQueueOps}
      />
    </div>,
  );

  // Who may take each card, the manual one included.
  const todo = screen.container.querySelector('section[data-column="todo"]')?.textContent ?? "";
  expect(todo).toContain("For @C");
  expect(todo).toContain("Manager assigns");
  expect(todo).not.toContain("Any member");

  await userEvent.click(
    screen.getByRole("button", { name: "Actions for Review the payment flow" }),
  );
  await userEvent.click(page.getByRole("menuitem", { name: "Send pay now to" }));
  await expect.element(page.getByRole("menuitem", { name: "@C" })).toBeVisible();
  const order = page
    .getByRole("menuitem")
    .all()
    .flatMap((item) => item.element().textContent?.match(/@\w+$/)?.[0] ?? []);
  expect(order).toEqual(["@C", "@B", "@A"]);
  await userEvent.click(page.getByRole("menuitem", { name: "@C" }));
  expect(onQueueOps).toHaveBeenCalledWith([{ kind: "send", key: "pay", to: target.name }]);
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

  // Needs you keeps its actions on the card; a working card has them in its menu.
  const buttons = screen.getByRole("button", { name: "Mark task as done" }).all();
  expect(buttons).toHaveLength(1);
  await userEvent.click(buttons[0]!);
  expect(onCompleteTask).toHaveBeenCalledWith(stopped);
  await userEvent.click(screen.getByRole("button", { name: "Actions for Running review" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Mark task as done" }));
  expect(onCompleteTask).toHaveBeenCalledWith(running);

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
  expect(readOnlyScreen.getByRole("button", { name: /^Actions for/ }).all()).toHaveLength(0);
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
  expect(text).toContain("↳ #1 Login polish");
  expect(text).toContain("Reviewer");
  expect(text).toContain("reviewing");
  expect(text).toContain("Done by @Dev");
  expect(titles("Checking")).toEqual(["Fix the login"]);
  expect(titles("Done")).toEqual([]);
  await expect.element(page.getByText("#2", { exact: true })).toBeVisible();
});

it("keeps a failed card in Needs you, uncounted, after the manager's take-over turn", async () => {
  const lead = { ...createAgent({ name: "Lead" }), groupId: "team" };
  const dev = { ...createAgent({ name: "Dev" }), groupId: "team" };
  const base = { progress: 0, startedAt: AT, finishedAt: AT, result: "" };
  const tasks: ReadonlyArray<WorkspaceTask> = [
    { ...base, id: "ok", agentId: dev.id, title: "Write tests", status: "completed" },
    { ...base, id: "fix", agentId: dev.id, title: "Fix login", status: "failed" },
  ].map((task, index) => ({ ...task, assignedBy: lead.id, card: index + 7 }) as WorkspaceTask);
  const takeOver: WorkspaceTask = {
    ...base,
    id: "turn",
    agentId: lead.id,
    title: "[@Dev stopped before finishing: it ended its turn without writing anything]",
    status: "completed",
    card: 8,
    supersedes: "fix",
    takeover: true,
  };
  const saved = [...tasks, takeOver];
  const cards = boardCards({ agents: [lead, dev], tasks: saved }, "team");
  await using _screen = await render(
    <div className="flex h-[640px] w-[1200px] flex-col">
      <TeamTasksPanel
        tasks={saved}
        cards={cards}
        members={[lead, dev]}
        deputyName="Lead"
        onSendTask={vi.fn()}
      />
    </div>,
  );
  await expect.element(page.getByText("1 of 2 tasks done")).toBeVisible();
  expect(titles("Needs you")).toEqual(["Fix login"]);
  expect(titles("Done")).toEqual(["Write tests"]);
  // The chat's chip shows this stage.
  expect(cards.get(8)?.stage).toBe("needs-you");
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
