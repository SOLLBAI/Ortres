import { scopeThreadRef } from "@ortres/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@ortres/contracts";
import { msg, T, useGT, useMessages } from "gt-react";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  ChevronDownIcon,
  CircleCheckIcon,
  GitBranchIcon,
  ListChecksIcon,
  PlusIcon,
  SendIcon,
  StarIcon,
  Trash2Icon,
  Undo2Icon,
} from "lucide-react";
import { useState, type ReactNode } from "react";

import { STATUS_PALETTE, statusDotClass } from "~/lib/statusPalette";
import { cn } from "~/lib/utils";
import { useQuietThreadShell } from "~/state/entities";
import { Button } from "../ui/button";
import { AgentAvatar, SegmentedTabs } from "./WorkspaceChrome";
import { isWaitingInQueue, orderWaiting, type QueueOp } from "./taskQueue";
import {
  BOARD_COLUMN_LABEL,
  BOARD_COLUMNS,
  boardColumn,
  latestTakeovers,
  splitIssueNumber,
  taskStatusTone,
  type BoardColumn,
} from "./teamTaskBoard";
import type { BoardCard } from "./taskCards";
import type { WorkspaceAgent, WorkspaceTask } from "./types";

type Status = WorkspaceTask["status"];
type Filter = "all" | "queue" | "active" | "stopped" | "finished";

const STATUS_LABEL: Readonly<Record<Status, string>> = {
  running: msg("In progress"),
  queued: msg("Waiting"),
  stopped: msg("Stopped"),
  failed: msg("Failed"),
  completed: msg("Done"),
};

const isWaiting = (task: WorkspaceTask) => task.status === "queued";
const isFinished = (task: WorkspaceTask) => task.status === "completed" || task.status === "failed";

/** Newest first for work that ended: what just failed or finished is what people look for. */
function newestFinishedFirst(a: WorkspaceTask, b: WorkspaceTask): number {
  const at = (task: WorkspaceTask) => Date.parse(task.finishedAt ?? task.startedAt) || 0;
  return at(b) - at(a);
}

/**
 * The status a task shows in this panel. A run the user stopped is held for Continue with its
 * request (and task) still `running`, but nobody is working on it: it reads as Stopped, in the
 * Needs you column and out of the Active count, until Continue resumes it.
 */
export function displayStatus(task: WorkspaceTask, stoppedTaskIds: ReadonlySet<string>): Status {
  return task.status === "running" && stoppedTaskIds.has(task.id) ? "stopped" : task.status;
}

/** Tasks whose member's run is actually going: running and not held stopped. */
export function isActiveTask(task: WorkspaceTask, stoppedTaskIds: ReadonlySet<string>): boolean {
  return displayStatus(task, stoppedTaskIds) === "running";
}

/** The Done column shows this many of the newest cards until the user asks for all of them. */
export const DONE_COLLAPSE_THRESHOLD = 20;

function formatTime(value: string | null): string {
  if (value === null) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/**
 * A team's tasks as a board: the work its deputy handed to members, in columns by where it stands
 * (To do, Working, Checking, Needs you, Done). Each card has a status dot from the shared status
 * palette, who has it and their branch, and, once finished, what they answered.
 */
export function TeamTasksPanel({
  stoppedTaskIds = new Set<string>(),
  tasks,
  members,
  deputyName,
  environmentId,
  onSendTask,
  onCompleteTask,
  onReturnTask,
  onQueueOps,
  managerId = null,
  readOnly = false,
  cards,
}: {
  /** The team's board cards (see boardCards): a card stands in the column the team chat moved it to. */
  cards?: ReadonlyMap<number, BoardCard> | undefined;
  /** The team's id. */
  teamId?: string | null;
  /** Tasks whose runs the user stopped and that wait for Continue (see stoppedTaskIds). */
  stoppedTaskIds?: ReadonlySet<string>;
  tasks: ReadonlyArray<WorkspaceTask>;
  members: ReadonlyArray<WorkspaceAgent>;
  deputyName: string | null;
  /** Where the members' sessions run, to show the branch each one works on. */
  environmentId?: string | undefined;
  /** Sends a waiting task to its member's session. */
  onSendTask: (task: WorkspaceTask) => void;
  /** Marks a running or stopped task as completed so a stuck member is unblocked. */
  onCompleteTask?: ((task: WorkspaceTask) => void) | undefined;
  /** Takes a card back from its member to To do, so it can go to someone else. */
  onReturnTask?: ((task: WorkspaceTask) => void) | undefined;
  /** The user's queue edits; the same QueueOps the manager's tools apply. */
  onQueueOps?: ((ops: ReadonlyArray<QueueOp>) => void) | undefined;
  /** The team's manager; it does not take queue tasks. */
  managerId?: string | null;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [filter, setFilter] = useState<Filter>("all");
  const [memberId, setMemberId] = useState<string | null>(null);
  const [showAllDone, setShowAllDone] = useState(false);
  // One card per piece of work: a card's newest task stands for it (a review, a send-back).
  const assigned = onePerCard(
    latestTakeovers(tasks.filter((task) => task.assignedBy !== undefined)),
  );
  const cardOf = (task: WorkspaceTask) =>
    task.card === undefined ? undefined : cards?.get(task.card);
  const columnOf = (task: WorkspaceTask): BoardColumn => {
    const status = displayStatus(task, stoppedTaskIds);
    if (status === "stopped" && task.returned !== true) return "needs-you";
    return cardOf(task)?.stage ?? boardColumn(status);
  };
  // An empty team still shows its board, with how cards get onto it.
  const emptyHint =
    assigned.length > 0
      ? null
      : deputyName === null
        ? gt("No cards yet. The team's lead puts work in To do, then hands it to a member.")
        : gt("No cards yet. @{name} puts work in To do, then hands it to a member.", {
            name: deputyName,
          });

  const byId = new Map(members.map((member) => [member.id, member]));
  const titleById = new Map(tasks.map((task) => [task.id, task.title]));
  const owners = members.filter((member) => assigned.some((task) => task.agentId === member.id));
  const done = assigned.filter((task) => task.status === "completed").length;
  const active = assigned.filter((task) => isActiveTask(task, stoppedTaskIds)).length;
  const waiting = assigned.filter(isWaiting).length;
  const stopped = assigned.filter(
    (task) => displayStatus(task, stoppedTaskIds) === "stopped",
  ).length;
  const finished = assigned.filter(isFinished).length;
  const shown = assigned.filter(
    (task) =>
      (memberId === null || task.agentId === memberId) &&
      (filter === "all" ||
        (filter === "queue" && isWaiting(task)) ||
        (filter === "active" && isActiveTask(task, stoppedTaskIds)) ||
        (filter === "stopped" && displayStatus(task, stoppedTaskIds) === "stopped") ||
        (filter === "finished" && isFinished(task))),
  );
  const waitingForTeam = orderWaiting(assigned);

  const cardsIn = (column: BoardColumn): ReadonlyArray<WorkspaceTask> => {
    const cards = shown.filter((task) => columnOf(task) === column);
    switch (column) {
      // To do lists tasks in the order they will be given out; a queued task from before queues
      // existed goes after the managed ones.
      case "todo":
        return [
          ...orderWaiting(cards),
          ...cards.filter((task) => isWaiting(task) && !isWaitingInQueue(task)),
        ];
      case "working":
      case "checking":
        return cards;
      case "needs-you":
      case "done":
        return [...cards].sort(newestFinishedFirst);
    }
  };
  // The full board while nothing is filtered; a filter keeps only the columns it matches.
  const columns = BOARD_COLUMNS.flatMap((column) => {
    const cards = cardsIn(column);
    return filter === "all" || cards.length > 0 ? [{ column, cards }] : [];
  });

  const renderCard = (task: WorkspaceTask) => (
    <TaskCard
      key={task.id}
      card={cardOf(task)}
      parentTitle={(() => {
        const parent = cardOf(task)?.parent;
        return parent === undefined ? undefined : cards?.get(parent)?.title;
      })()}
      displayStatus={displayStatus(task, stoppedTaskIds)}
      task={task}
      environmentId={environmentId}
      // A queued task is held by the manager until a member takes it.
      owner={
        isWaitingInQueue(task) || task.returned === true ? null : (byId.get(task.agentId) ?? null)
      }
      poolNames={(task.queue?.pool ?? []).flatMap((id) => {
        const name = byId.get(id)?.name;
        return name === undefined ? [] : [name];
      })}
      excludeNames={(task.queue?.exclude ?? []).flatMap((id) => {
        const name = byId.get(id)?.name;
        return name === undefined ? [] : [name];
      })}
      from={task.assignedBy === undefined ? null : (byId.get(task.assignedBy) ?? null)}
      dependsOnTitles={(task.dependsOn ?? []).map((id) => titleById.get(id) ?? id)}
      onSend={readOnly || isWaitingInQueue(task) ? undefined : () => onSendTask(task)}
      onComplete={readOnly || onCompleteTask === undefined ? undefined : () => onCompleteTask(task)}
      onReturn={
        readOnly || onReturnTask === undefined || task.card === undefined || task.returned === true
          ? undefined
          : () => onReturnTask(task)
      }
      queueControls={
        onQueueOps === undefined || readOnly || !isWaitingInQueue(task) ? undefined : (
          <QueueControls
            task={task}
            queue={waitingForTeam}
            members={members.filter((member) => member.id !== managerId)}
            onOps={onQueueOps}
          />
        )
      }
    />
  );

  return (
    <div
      className={cn("flex min-h-0 flex-1 flex-col", readOnly && "pointer-events-none opacity-60")}
    >
      <div className="shrink-0 space-y-2.5 border-b border-border px-3 py-3">
        <div className="flex flex-wrap items-center gap-3">
          <div className="min-w-40 flex-1 basis-56">
            <p className="text-xs font-medium">
              {gt("{done} of {count} tasks done", { done, count: assigned.length })}
            </p>
            <div
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={assigned.length}
              aria-valuenow={done}
              className="mt-1.5 h-1.5 overflow-hidden rounded-full bg-muted"
            >
              <div
                className={cn(
                  "h-full rounded-full transition-[width]",
                  STATUS_PALETTE.done.dotClass,
                )}
                style={{
                  width: `${assigned.length === 0 ? 0 : Math.round((done / assigned.length) * 100)}%`,
                }}
              />
            </div>
          </div>
          <SegmentedTabs
            className="min-w-0 max-w-full flex-1 basis-64"
            value={filter}
            onChange={setFilter}
            tabs={[
              { id: "all", label: gt("All"), badge: assigned.length },
              { id: "queue", label: gt("Queue"), badge: waiting },
              { id: "active", label: gt("Active"), badge: active },
              { id: "stopped", label: gt("Stopped"), badge: stopped },
              { id: "finished", label: gt("Finished"), badge: finished },
            ]}
          />
        </div>
        {filter === "queue" && !readOnly && onQueueOps !== undefined ? (
          <QueueAddForm
            members={members.filter((member) => member.id !== managerId)}
            onSubmit={onQueueOps}
          />
        ) : null}
        {owners.length > 1 ? (
          // Pick a member to see only their tasks; pick them again to see everyone's.
          <div className="flex flex-wrap items-center gap-1">
            {owners.map((member) => {
              const selected = memberId === member.id;
              return (
                <button
                  key={member.id}
                  type="button"
                  aria-pressed={selected}
                  className={cn(
                    "flex items-center gap-1.5 rounded-full border py-0.5 ps-0.5 pe-2 text-3xs transition-colors",
                    selected
                      ? "border-primary/50 bg-primary/10 text-foreground"
                      : "border-border text-muted-foreground hover:bg-accent/60",
                  )}
                  onClick={() => setMemberId(selected ? null : member.id)}
                >
                  <AgentAvatar
                    name={member.name}
                    color={member.color}
                    avatar={member.avatar}
                    size="xs"
                  />
                  <span className="max-w-24 truncate">@{member.name}</span>
                  <span className="tabular-nums opacity-70">
                    {assigned.filter((task) => task.agentId === member.id).length}
                  </span>
                </button>
              );
            })}
          </div>
        ) : null}
      </div>

      {emptyHint === null ? null : (
        <p className="flex shrink-0 items-center gap-1.5 px-3 pt-3 text-3xs text-muted-foreground">
          <ListChecksIcon aria-hidden className="size-3.5" />
          {emptyHint}
        </p>
      )}
      {shown.length === 0 && filter !== "all" ? (
        <p className="py-8 text-center text-3xs text-muted-foreground">
          {filter === "queue" ? (
            <T>Nothing is waiting in the queue.</T>
          ) : (
            <T>No tasks match this filter.</T>
          )}
        </p>
      ) : (
        <div className="flex min-h-0 flex-1 gap-2 overflow-x-auto px-3 py-3">
          {columns.map(({ column, cards }) => {
            const label = messages(BOARD_COLUMN_LABEL[column]);
            const capped =
              column === "done" && !showAllDone && cards.length > DONE_COLLAPSE_THRESHOLD;
            const visible = capped ? cards.slice(0, DONE_COLLAPSE_THRESHOLD) : cards;
            return (
              <section
                key={column}
                aria-label={label}
                data-column={column}
                className="flex min-h-0 min-w-52 flex-1 basis-0 flex-col rounded-xl bg-muted/40"
              >
                <h3 className="flex shrink-0 items-center gap-1.5 px-2.5 pt-2 pb-1.5 text-4xs font-semibold uppercase tracking-widest text-muted-foreground">
                  {label}
                  <span className="rounded-full bg-muted px-1.5 py-px tabular-nums text-foreground">
                    {cards.length}
                  </span>
                </h3>
                <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1.5">
                  {cards.length === 0 ? (
                    <p className="px-1 py-3 text-center text-4xs text-muted-foreground/70">
                      {column === "checking" ? <T>Nothing to check yet</T> : <T>Nothing here</T>}
                    </p>
                  ) : (
                    <ul className="space-y-1.5">{visible.map(renderCard)}</ul>
                  )}
                  {capped ? (
                    <button
                      type="button"
                      className="mt-1.5 w-full rounded-md py-1 text-4xs font-medium text-muted-foreground hover:bg-accent/60 hover:text-foreground"
                      onClick={() => setShowAllDone(true)}
                    >
                      {gt("Show all {count}", { count: cards.length })}
                    </button>
                  ) : null}
                </div>
              </section>
            );
          })}
        </div>
      )}
    </div>
  );
}

/** The branch a member's session works on, read from its thread. */
function MemberBranch({
  environmentId,
  threadId,
}: {
  environmentId: string | undefined;
  threadId: string | undefined;
}) {
  const ref =
    environmentId === undefined || threadId === undefined
      ? null
      : scopeThreadRef(environmentId as EnvironmentId, threadId as ThreadId);
  const branch = useQuietThreadShell(ref)?.branch ?? null;
  if (branch === null || branch === "") return null;
  return (
    <span className="flex min-w-0 items-center gap-0.5 font-mono">
      <GitBranchIcon aria-hidden className="size-2.5 shrink-0" />
      <span className="truncate">{branch}</span>
    </span>
  );
}

/** Keeps each card's newest task, so a card shows once however many tasks it went through. */
function onePerCard(tasks: ReadonlyArray<WorkspaceTask>): ReadonlyArray<WorkspaceTask> {
  const newest = new Map<number, string>();
  for (const task of tasks) if (task.card !== undefined) newest.set(task.card, task.id);
  return tasks.filter((task) => task.card === undefined || newest.get(task.card) === task.id);
}

function TaskCard({
  card,
  parentTitle,
  displayStatus: shownStatus,
  task,
  environmentId,
  owner,
  poolNames,
  excludeNames,
  from,
  dependsOnTitles,
  onSend,
  onComplete,
  onReturn,
  queueControls,
}: {
  /** The board card the task stands for, when it has one. */
  card?: BoardCard | undefined;
  /** The title of the card this one is part of, such as a brief handed to several members. */
  parentTitle?: string | undefined;
  /** The status the card shows; a held stopped run reads stopped, though its task is running. */
  displayStatus: Status;
  task: WorkspaceTask;
  environmentId: string | undefined;
  /** Who works on it; null while it waits in the queue for a member. */
  owner: WorkspaceAgent | null;
  /** Who may take a queued task; empty means any member. */
  poolNames: ReadonlyArray<string>;
  /** Members excluded from a queued task; empty means nobody is excluded. */
  excludeNames: ReadonlyArray<string>;
  from: WorkspaceAgent | null;
  dependsOnTitles: ReadonlyArray<string>;
  onSend: (() => void) | undefined;
  onComplete?: (() => void) | undefined;
  /** Takes the card back to To do; absent where it cannot be. */
  onReturn?: (() => void) | undefined;
  /** The user's edit buttons for a task still waiting in the queue. */
  queueControls?: ReactNode;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [open, setOpen] = useState(false);
  const result = task.result.trim();
  const workSoFar = (task.workSoFar ?? "").trim();
  const finished = shownStatus !== "running";
  const time = formatTime(finished ? task.finishedAt : task.startedAt);
  // Grey until someone is on it, pulsing while they work, then needs you, failed or done.
  const tone = taskStatusTone(shownStatus);
  // A card reads as the work it stands for, not as its latest step ("Review card #2").
  const { issue, rest } = splitIssueNumber(card?.title ?? task.title);
  // The branch is the member's current one, so it only says something while they are on this.
  const showBranch = shownStatus === "running" || shownStatus === "stopped";
  return (
    <li
      className="rounded-lg border border-border bg-card px-2.5 py-2 shadow-xs"
      data-status={shownStatus}
    >
      <div className="flex items-start gap-2">
        <span
          role="img"
          aria-label={messages(STATUS_LABEL[shownStatus])}
          data-tone={tone}
          className={cn("mt-1 size-2 shrink-0 rounded-full", statusDotClass(tone))}
        />
        <div className="min-w-0 flex-1">
          {card?.parent === undefined ? null : (
            <p className="truncate text-4xs text-muted-foreground">
              {`↳ #${card.parent}`}
              {parentTitle === undefined ? null : ` ${parentTitle}`}
            </p>
          )}
          <p className="line-clamp-2 text-xs leading-relaxed">
            {card === undefined ? null : (
              <span className="me-1 font-mono font-medium text-muted-foreground">{`#${card.number}`}</span>
            )}
            {issue === null ? null : (
              <span className="me-1 font-mono text-muted-foreground">{issue}</span>
            )}
            {rest}
          </p>
          <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-4xs text-muted-foreground">
            {card === undefined || card.children.length === 0 ? null : (
              <span className="font-mono">
                {gt("{count} sub-cards", { count: card.children.length })}
              </span>
            )}
            {owner === null ? null : (
              <span
                data-assignee
                className={cn(
                  "flex items-center gap-1 font-medium text-foreground",
                  tone === "running" && STATUS_PALETTE.running.textClass,
                )}
              >
                <AgentAvatar
                  name={owner.name}
                  color={owner.color}
                  avatar={owner.avatar}
                  size="xs"
                />
                @{owner.name}
              </span>
            )}
            {owner !== null && showBranch ? (
              <MemberBranch environmentId={environmentId} threadId={owner.threadId} />
            ) : null}
            {task.queue === undefined || !isWaitingInQueue(task) ? null : (
              <>
                <span className="rounded bg-muted px-1 font-mono text-foreground">
                  {task.queue.key}
                </span>
                {task.queue.urgent === true ? (
                  <span className="font-medium text-warning-foreground">
                    <T>Urgent</T>
                  </span>
                ) : null}
                <span>
                  {poolNames.length === 0
                    ? excludeNames.length === 0
                      ? gt("Any member")
                      : gt("Anyone except {names}", {
                          names: excludeNames.map((name) => `@${name}`).join(", "),
                        })
                    : gt("For {names}", { names: poolNames.map((name) => `@${name}`).join(", ") })}
                </span>
                {(task.queue.after ?? []).length === 0 ? null : (
                  <span>{gt("After {keys}", { keys: (task.queue.after ?? []).join(", ") })}</span>
                )}
              </>
            )}
            {from === null ? null : <span>{gt("from @{name}", { name: from.name })}</span>}
            {time === "" ? null : <span className="tabular-nums">{time}</span>}
          </div>
          {dependsOnTitles.length > 0 ? (
            <p className="mt-1 text-4xs text-muted-foreground">
              <T>After</T>: {dependsOnTitles.join(", ")}
            </p>
          ) : null}
          {task.expectedOutput === undefined ? null : (
            <p className="mt-0.5 line-clamp-2 text-4xs text-muted-foreground">
              <T>Expected</T>: {task.expectedOutput}
            </p>
          )}
          {task.parentTodoId === undefined ? null : (
            <p className="mt-0.5 text-4xs text-muted-foreground">
              <T>Project to-do</T>: {task.parentTodoId}
            </p>
          )}
        </div>
      </div>
      {(task.status === "queued" && onSend !== undefined) ||
      ((shownStatus === "running" || shownStatus === "stopped") && onComplete !== undefined) ||
      (shownStatus !== "completed" && shownStatus !== "queued" && onReturn !== undefined) ? (
        <div className="mt-1.5 flex flex-wrap justify-end gap-1">
          {task.status === "queued" && onSend !== undefined ? (
            <Button
              aria-label={gt("Send this task to {name}", { name: owner?.name ?? "" })}
              size="xs"
              variant="outline"
              onClick={onSend}
            >
              <SendIcon className="size-3" />
              <T>Send</T>
            </Button>
          ) : null}
          {(shownStatus === "running" || shownStatus === "stopped") && onComplete !== undefined ? (
            <Button
              aria-label={gt("Mark task as done")}
              size="xs"
              variant="outline"
              onClick={onComplete}
            >
              <CircleCheckIcon className="size-3" />
              <T>Mark done</T>
            </Button>
          ) : null}
          {shownStatus !== "completed" && shownStatus !== "queued" && onReturn !== undefined ? (
            <Button
              aria-label={gt("Take this card back to To do")}
              size="xs"
              variant="outline"
              onClick={onReturn}
            >
              <Undo2Icon className="size-3" />
              <T>Return</T>
            </Button>
          ) : null}
        </div>
      ) : null}
      {queueControls}
      {finished && result.length > 0 ? (
        // What the member answered, folded to a few lines until opened.
        <div className="mt-2 ps-4">
          <p
            className={cn(
              "whitespace-pre-wrap rounded-lg bg-muted/50 px-2.5 py-2 text-3xs leading-relaxed text-muted-foreground",
              !open && "line-clamp-3",
            )}
          >
            {result}
          </p>
          <button
            type="button"
            aria-expanded={open}
            className="mt-1 flex items-center gap-0.5 text-4xs font-medium text-muted-foreground hover:text-foreground"
            onClick={() => setOpen((value) => !value)}
          >
            {open ? gt("Show less") : gt("Show answer")}
            <ChevronDownIcon className={cn("size-3 transition-transform", open && "rotate-180")} />
          </button>
        </div>
      ) : null}
      {task.status === "stopped" && workSoFar.length > 0 ? (
        <div className="mt-2 ps-4">
          <p className="text-4xs font-medium uppercase tracking-widest text-muted-foreground">
            <T>Work so far</T>
          </p>
          <p
            className={cn(
              "mt-1 whitespace-pre-wrap rounded-lg bg-muted/50 px-2.5 py-2 text-3xs leading-relaxed text-muted-foreground",
              !open && "line-clamp-3",
            )}
          >
            {workSoFar}
          </p>
          <button
            type="button"
            aria-expanded={open}
            className="mt-1 flex items-center gap-0.5 text-4xs font-medium text-muted-foreground hover:text-foreground"
            onClick={() => setOpen((value) => !value)}
          >
            {open ? gt("Show less") : gt("Show work so far")}
            <ChevronDownIcon className={cn("size-3 transition-transform", open && "rotate-180")} />
          </button>
        </div>
      ) : null}
    </li>
  );
}

const queueKeyFromTitle = (title: string) => {
  const slug = title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80);
  return slug === "" ? "task" : slug;
};

/** Adds one task to the team's queue, with the manager's key/after semantics. */
function QueueAddForm({
  members,
  onSubmit,
}: {
  members: ReadonlyArray<WorkspaceAgent>;
  onSubmit: (ops: ReadonlyArray<QueueOp>) => void;
}) {
  const gt = useGT();
  const [key, setKey] = useState("");
  const [title, setTitle] = useState("");
  const [memberId, setMemberId] = useState("");
  const [urgent, setUrgent] = useState(false);
  const [after, setAfter] = useState("");
  const member =
    memberId.startsWith("except:") === false
      ? members.find((candidate) => candidate.id === memberId)
      : undefined;
  const excluded = memberId.startsWith("except:")
    ? members.find((candidate) => candidate.id === memberId.slice("except:".length))
    : undefined;
  const afterKeys = after
    .split(",")
    .map((value) => value.trim())
    .filter((value) => value !== "");
  return (
    <form
      className="flex flex-wrap items-center gap-1.5"
      onSubmit={(event) => {
        event.preventDefault();
        const task = title.trim();
        if (task === "") return;
        onSubmit([
          {
            kind: "add",
            key: key.trim() === "" ? queueKeyFromTitle(task) : key.trim(),
            task,
            // Left on Manual, the card waits in To do until someone hands it out.
            ...(member !== undefined
              ? { to: [member.name] }
              : memberId === "any"
                ? { to: ["any"] }
                : {}),
            ...(excluded === undefined ? {} : { exclude: [excluded.name] }),
            ...(urgent ? { urgent: true } : {}),
            ...(afterKeys.length === 0 ? {} : { after: afterKeys }),
          },
        ]);
        setKey("");
        setTitle("");
        setAfter("");
        setUrgent(false);
      }}
    >
      <input
        aria-label={gt("Queue key")}
        className="h-6 w-24 rounded-md border border-border bg-background px-1.5 text-3xs"
        placeholder={gt("key")}
        value={key}
        onChange={(event) => setKey(event.target.value)}
      />
      <input
        aria-label={gt("Queue task")}
        className="h-6 min-w-40 flex-1 rounded-md border border-border bg-background px-1.5 text-3xs"
        placeholder={gt("What should a member do?")}
        value={title}
        onChange={(event) => setTitle(event.target.value)}
      />
      <select
        aria-label={gt("Queue member pool")}
        className="h-6 rounded-md border border-border bg-background px-1 text-3xs"
        value={memberId}
        onChange={(event) => setMemberId(event.target.value)}
      >
        <option value="">{gt("Manual (no auto)")}</option>
        <option value="any">{gt("Any member")}</option>
        {members.map((option) => (
          <option key={option.id} value={option.id}>
            @{option.name}
          </option>
        ))}
        {members.map((option) => (
          <option key={`except-${option.id}`} value={`except:${option.id}`}>
            {gt("Anyone except @{name}", { name: option.name })}
          </option>
        ))}
      </select>
      <input
        aria-label={gt("Queue after keys")}
        className="h-6 w-28 rounded-md border border-border bg-background px-1.5 text-3xs"
        placeholder={gt("after keys")}
        value={after}
        onChange={(event) => setAfter(event.target.value)}
      />
      <label className="flex items-center gap-1 text-3xs text-muted-foreground">
        <input
          type="checkbox"
          checked={urgent}
          onChange={(event) => setUrgent(event.target.checked)}
        />
        <T>Urgent</T>
      </label>
      <Button type="submit" size="xs" variant="outline" disabled={title.trim() === ""}>
        <PlusIcon className="size-3" />
        <T>Add</T>
      </Button>
    </form>
  );
}

/** Move, mark, restrict, send or remove a task still waiting in the queue. */
function QueueControls({
  task,
  queue,
  members,
  onOps,
}: {
  task: WorkspaceTask;
  queue: ReadonlyArray<WorkspaceTask>;
  members: ReadonlyArray<WorkspaceAgent>;
  onOps: (ops: ReadonlyArray<QueueOp>) => void;
}) {
  const gt = useGT();
  const key = task.queue?.key ?? "";
  const rankKey = (candidate: WorkspaceTask) =>
    `${candidate.queue?.next === true ? 0 : 1}:${candidate.queue?.urgent === true ? 0 : 1}`;
  // Urgent (and "next") tasks always sort first, so moving happens among peers of that rank.
  const peers = queue.filter((candidate) => rankKey(candidate) === rankKey(task));
  const index = peers.findIndex((candidate) => candidate.id === task.id);
  const before = index > 0 ? peers[index - 1]?.queue?.key : undefined;
  const afterNext = index >= 0 ? peers[index + 2]?.queue?.key : undefined;
  const pool = task.queue?.pool?.[0];
  const excluded = task.queue?.exclude?.[0];
  // "Send now" defaults to the member the task is for: its pool member, else the first idle
  // member. A hand-picked target sticks even after the pool changes, but falls back if its
  // member left the list.
  const poolMember = pool === undefined ? undefined : members.find((member) => member.id === pool);
  const fallbackMember = members.find((member) => member.status === "idle") ?? members[0];
  const [manualSendTo, setManualSendTo] = useState<string | null>(null);
  const sendMember =
    (manualSendTo === null ? undefined : members.find((member) => member.id === manualSendTo)) ??
    poolMember ??
    fallbackMember;
  const sendTo = sendMember?.id ?? "";
  return (
    <div className="mt-2 flex flex-wrap items-center gap-1 ps-4 text-4xs">
      <Button
        size="xs"
        variant="ghost"
        aria-label={gt("Move {key} up", { key })}
        disabled={before === undefined}
        onClick={() => onOps([{ kind: "reorder", key, before: before! }])}
      >
        <ArrowUpIcon className="size-3" />
      </Button>
      <Button
        size="xs"
        variant="ghost"
        aria-label={gt("Move {key} down", { key })}
        disabled={index < 0 || index === peers.length - 1}
        onClick={() =>
          onOps([
            afterNext === undefined
              ? { kind: "reorder", key }
              : { kind: "reorder", key, before: afterNext },
          ])
        }
      >
        <ArrowDownIcon className="size-3" />
      </Button>
      <Button
        size="xs"
        variant="ghost"
        aria-pressed={task.queue?.urgent === true}
        aria-label={gt("Make {key} urgent", { key })}
        onClick={() => onOps([{ kind: "edit", key, urgent: task.queue?.urgent !== true }])}
      >
        <StarIcon className={cn("size-3", task.queue?.urgent === true && "fill-current")} />
      </Button>
      <label className="flex items-center gap-1 whitespace-nowrap">
        <span className="text-muted-foreground">
          <T>For</T>
        </span>
        <select
          aria-label={gt("Who may take {key}", { key })}
          className="h-6 rounded-md border border-border bg-background px-1 text-3xs"
          value={
            pool ??
            (excluded !== undefined
              ? `except:${excluded}`
              : task.queue?.manual === true
                ? ""
                : "any")
          }
          onChange={(event) => {
            const value = event.target.value;
            const exceptMember = value.startsWith("except:")
              ? members.find((candidate) => candidate.id === value.slice("except:".length))
              : undefined;
            const member =
              exceptMember === undefined && value !== "" && value !== "any"
                ? members.find((candidate) => candidate.id === value)
                : undefined;
            onOps([
              {
                kind: "edit",
                key,
                to: member !== undefined ? [member.name] : value === "any" ? ["any"] : [],
                exclude: exceptMember === undefined ? [] : [exceptMember.name],
              },
            ]);
          }}
        >
          <option value="">{gt("Manual (no auto)")}</option>
          <option value="any">{gt("Any member")}</option>
          {members.map((member) => (
            <option key={member.id} value={member.id}>
              @{member.name}
            </option>
          ))}
          {members.map((member) => (
            <option key={`except-${member.id}`} value={`except:${member.id}`}>
              {gt("Anyone except @{name}", { name: member.name })}
            </option>
          ))}
        </select>
      </label>
      <label className="flex items-center gap-1 whitespace-nowrap">
        <span className="text-muted-foreground">
          <T>Send to</T>
        </span>
        <select
          aria-label={gt("Send {key} now to", { key })}
          className="h-6 rounded-md border border-border bg-background px-1 text-3xs"
          value={sendTo}
          onChange={(event) => setManualSendTo(event.target.value)}
        >
          {members.map((member) => (
            <option key={member.id} value={member.id}>
              @{member.name}
            </option>
          ))}
        </select>
      </label>
      <Button
        size="xs"
        variant="outline"
        disabled={sendMember === undefined}
        aria-label={gt("Send {key} now", { key })}
        onClick={() => {
          if (sendMember !== undefined) {
            onOps([{ kind: "send", key, to: sendMember.name }]);
          }
        }}
      >
        <SendIcon className="size-3" />
        <T>Send now</T>
      </Button>
      <Button
        size="xs"
        variant="ghost"
        aria-label={gt("Remove {key} from the queue", { key })}
        onClick={() => onOps([{ kind: "remove", key }])}
      >
        <Trash2Icon className="size-3" />
      </Button>
    </div>
  );
}
