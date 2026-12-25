import {
  DndContext,
  type DragEndEvent,
  PointerSensor,
  closestCenter,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { restrictToParentElement, restrictToVerticalAxis } from "@dnd-kit/modifiers";
import { SortableContext, useSortable, verticalListSortingStrategy } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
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
  MoreHorizontalIcon,
  PlusIcon,
  SendIcon,
  StarIcon,
  Trash2Icon,
  Undo2Icon,
  UsersIcon,
} from "lucide-react";
import { type ComponentProps, useState } from "react";

import { STATUS_PALETTE, statusDotClass } from "~/lib/statusPalette";
import { cn } from "~/lib/utils";
import { useQuietThreadShell } from "~/state/entities";
import { Button } from "../ui/button";
import {
  Menu,
  MenuItem,
  MenuItemLabel,
  MenuPopup,
  MenuRadioGroup,
  MenuRadioItem,
  MenuRadioItemIndicator,
  MenuSeparator,
  MenuSub,
  MenuSubPopup,
  MenuSubTrigger,
  MenuTrigger,
} from "../ui/menu";
import { AgentAvatar } from "./WorkspaceChrome";
import { TEAM_AUTO_HANDOUT } from "@ortres/shared/teamWork";
import {
  isWaitingInQueue,
  orderWaiting,
  type QueueOp,
  type QueueWait,
  waitsForHand,
} from "./taskQueue";
import {
  BOARD_COLUMN_LABEL,
  BOARD_COLUMNS,
  boardColumn,
  latestTakeovers,
  splitIssueNumber,
  taskStatusTone,
  type BoardColumn,
} from "./teamTaskBoard";
import { type BoardCard, restsInWorking } from "./taskCards";
import type { WorkspaceAgent, WorkspaceTask } from "./types";

type Status = WorkspaceTask["status"];

const STATUS_LABEL: Readonly<Record<Status, string>> = {
  running: msg("In progress"),
  queued: msg("Waiting"),
  stopped: msg("Stopped"),
  failed: msg("Failed"),
  completed: msg("Done"),
};

const isWaiting = (task: WorkspaceTask) => task.status === "queued";

/** Newest first for work that ended: what just failed or finished is what people look for. */
function newestFinishedFirst(a: WorkspaceTask, b: WorkspaceTask): number {
  const at = (task: WorkspaceTask) => Date.parse(task.finishedAt ?? task.startedAt) || 0;
  return at(b) - at(a);
}

/**
 * The status a task shows in this panel. A run the user stopped is held for Continue with its
 * request (and task) still `running`, but nobody is working on it: it reads as Stopped, in the
 * Needs you column, until Continue resumes it.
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

/**
 * A team's tasks as a board: the work its deputy handed to members, in columns by where it stands
 * (To do, Working, Checking, Needs you, Done). A card shows its status dot, number and title and
 * one line of who has it; its edits sit in a menu so the board stays readable.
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
  waits,
}: {
  /** Why a waiting card is not given out yet, by task (see queueWaits). */
  waits?: ReadonlyMap<string, QueueWait> | undefined;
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
  const [memberId, setMemberId] = useState<string | null>(null);
  const [showAllDone, setShowAllDone] = useState(false);
  const [adding, setAdding] = useState(false);
  // One card per piece of work: a card's newest task stands for it (a review, a send-back).
  const assigned = onePerCard(
    latestTakeovers(tasks.filter((task) => task.assignedBy !== undefined)),
  );
  const cardOf = (task: WorkspaceTask) =>
    task.card === undefined ? undefined : cards?.get(task.card);
  const columnOf = (task: WorkspaceTask): BoardColumn => {
    const status = displayStatus(task, stoppedTaskIds);
    // A cancelled card rests in Working until someone moves it; it asks nothing of the user.
    if (restsInWorking({ ...task, status })) return "working";
    if (status === "stopped" && task.returned !== true) return "needs-you";
    return cardOf(task)?.stage ?? boardColumn(status);
  };
  const canEditQueue = onQueueOps !== undefined && !readOnly;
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
  const workers = members.filter((member) => member.id !== managerId);
  const titleById = new Map(tasks.map((task) => [task.id, task.title]));
  // A card waiting in To do is held by the manager, not worked on: it names nobody.
  const holderOf = (task: WorkspaceTask) =>
    isWaitingInQueue(task) || task.returned === true ? null : task.agentId;
  const owners = members.filter((member) => assigned.some((task) => holderOf(task) === member.id));
  const done = assigned.filter((task) => task.status === "completed").length;
  const shown = assigned.filter((task) => memberId === null || holderOf(task) === memberId);
  const waitingForTeam = orderWaiting(assigned);
  const sensors = useSensors(useSensor(PointerSensor, { activationConstraint: { distance: 4 } }));
  const dropCard = (event: DragEndEvent) => {
    const at = (id: string | number | undefined) =>
      waitingForTeam.findIndex((task) => task.id === id);
    const moved = waitingForTeam[at(event.active.id)];
    const to = at(event.over?.id);
    if (moved?.queue === undefined || to === -1 || moved.id === event.over?.id) return;
    onQueueOps?.([{ kind: "reorder", key: moved.queue.key, position: to + 1 }]);
  };
  const names = (ids: ReadonlyArray<string> | undefined) =>
    (ids ?? []).flatMap((id) => {
      const name = byId.get(id)?.name;
      return name === undefined ? [] : [name];
    });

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

  const renderCard = (task: WorkspaceTask, column: BoardColumn) => {
    const card = cardOf(task);
    const parent = card?.parent;
    const shownStatus = displayStatus(task, stoppedTaskIds);
    const place = column === "todo" ? waitingForTeam.indexOf(task) : -1;
    const resting = restsInWorking(task);
    const Card = canEditQueue && place !== -1 ? SortableTaskCard : TaskCard;
    return (
      <Card
        key={task.id}
        place={place === -1 ? undefined : place + 1}
        wait={waits?.get(task.id)}
        onRemove={
          canEditQueue && resting && task.card !== undefined
            ? () => onQueueOps!([{ kind: "remove", key: `card #${task.card}` }])
            : undefined
        }
        card={card}
        parentTitle={parent === undefined ? undefined : cards?.get(parent)?.title}
        displayStatus={shownStatus}
        task={task}
        environmentId={environmentId}
        // A queued task is held by the manager until a member takes it.
        owner={
          isWaitingInQueue(task) || task.returned === true ? null : (byId.get(task.agentId) ?? null)
        }
        poolNames={names(task.queue?.pool)}
        excludeNames={names(task.queue?.exclude)}
        from={task.assignedBy === undefined ? null : (byId.get(task.assignedBy) ?? null)}
        dependsOnTitles={(task.dependsOn ?? []).map((id) => titleById.get(id) ?? id)}
        column={column}
        onSend={readOnly || isWaitingInQueue(task) ? undefined : () => onSendTask(task)}
        onComplete={
          readOnly || onCompleteTask === undefined ? undefined : () => onCompleteTask(task)
        }
        onReturn={
          readOnly ||
          onReturnTask === undefined ||
          task.card === undefined ||
          task.returned === true ||
          task.returning !== undefined
            ? undefined
            : () => onReturnTask(task)
        }
        queue={
          canEditQueue && isWaitingInQueue(task)
            ? { order: waitingForTeam, members: workers, onOps: onQueueOps! }
            : undefined
        }
      />
    );
  };

  return (
    <div
      className={cn("flex min-h-0 flex-1 flex-col", readOnly && "pointer-events-none opacity-60")}
    >
      <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-2 border-b border-border px-3 py-2">
        <div className="flex w-44 shrink-0 flex-col gap-1">
          <p className="text-xs font-medium">
            {gt("{done} of {count} tasks done", { done, count: assigned.length })}
          </p>
          <div
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={assigned.length}
            aria-valuenow={done}
            className="h-1 overflow-hidden rounded-full bg-muted"
          >
            <div
              className={cn("h-full rounded-full transition-[width]", STATUS_PALETTE.done.dotClass)}
              style={{
                width: `${assigned.length === 0 ? 0 : Math.round((done / assigned.length) * 100)}%`,
              }}
            />
          </div>
        </div>
        {owners.length > 1 ? (
          // Pick a member to see only their cards; pick them again to see everyone's.
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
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
                    {assigned.filter((task) => holderOf(task) === member.id).length}
                  </span>
                </button>
              );
            })}
          </div>
        ) : (
          <div className="flex-1" />
        )}
        {canEditQueue ? (
          <Button
            size="xs"
            variant="outline"
            aria-expanded={adding}
            onClick={() => setAdding(true)}
          >
            <PlusIcon className="size-3" />
            <T>Add card</T>
          </Button>
        ) : null}
      </div>

      {emptyHint === null ? null : (
        <p className="flex shrink-0 items-center gap-1.5 px-3 pt-3 text-3xs text-muted-foreground">
          <ListChecksIcon aria-hidden className="size-3.5" />
          {emptyHint}
        </p>
      )}
      <div className="flex min-h-0 flex-1 gap-2 overflow-x-auto px-3 py-3">
        {BOARD_COLUMNS.map((column) => {
          const cards = cardsIn(column);
          const label = messages(BOARD_COLUMN_LABEL[column]);
          const capped =
            column === "done" && !showAllDone && cards.length > DONE_COLLAPSE_THRESHOLD;
          const visible = capped ? cards.slice(0, DONE_COLLAPSE_THRESHOLD) : cards;
          const form =
            column === "todo" && adding && canEditQueue ? (
              <QueueAddForm
                members={workers}
                onSubmit={onQueueOps!}
                onClose={() => setAdding(false)}
              />
            ) : null;
          const list = (
            <ul className="space-y-1.5">{visible.map((task) => renderCard(task, column))}</ul>
          );
          return (
            <section
              key={column}
              aria-label={label}
              data-column={column}
              className="flex min-h-0 min-w-68 flex-1 basis-0 flex-col rounded-xl bg-muted/40"
            >
              <h3 className="flex shrink-0 items-center gap-1.5 px-2.5 pt-2 pb-1.5 text-4xs font-semibold uppercase tracking-widest text-muted-foreground">
                {label}
                <span className="tabular-nums">{cards.length}</span>
              </h3>
              <div className="min-h-0 flex-1 space-y-1.5 overflow-y-auto px-1.5 pb-1.5">
                {form}
                {cards.length === 0 ? (
                  form === null ? (
                    <p className="px-1 py-2 text-center text-4xs text-muted-foreground/60">
                      {column === "checking" ? <T>Nothing to check yet</T> : <T>Nothing here</T>}
                    </p>
                  ) : null
                ) : column === "todo" && canEditQueue ? (
                  <DndContext
                    sensors={sensors}
                    collisionDetection={closestCenter}
                    modifiers={[restrictToVerticalAxis, restrictToParentElement]}
                    onDragEnd={dropCard}
                  >
                    <SortableContext
                      items={waitingForTeam.map((task) => task.id)}
                      strategy={verticalListSortingStrategy}
                    >
                      {list}
                    </SortableContext>
                  </DndContext>
                ) : (
                  list
                )}
                {capped ? (
                  <button
                    type="button"
                    className="w-full rounded-md py-1 text-4xs font-medium text-muted-foreground hover:bg-accent/60 hover:text-foreground"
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

/** The user's edits to a card still waiting in To do. */
interface QueueEditing {
  /** The team's waiting cards in the order they are given out. */
  readonly order: ReadonlyArray<WorkspaceTask>;
  /** Members who may take queued work (everyone but the manager). */
  readonly members: ReadonlyArray<WorkspaceAgent>;
  readonly onOps: (ops: ReadonlyArray<QueueOp>) => void;
}

/** A card in To do the user can drag to another place in the queue. */
function SortableTaskCard(props: ComponentProps<typeof TaskCard>) {
  const { listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: props.task.id,
  });
  return (
    <TaskCard
      {...props}
      frame={{
        ref: setNodeRef,
        style: { transform: CSS.Translate.toString(transform), transition },
        className: cn("cursor-grab", isDragging && "relative z-10 cursor-grabbing shadow-md"),
        onPointerDown: (event) => {
          // Menus and dialogs opened from the card reach it through React, and text is typed in it.
          const target = event.target as Element;
          if (!event.currentTarget.contains(target)) return;
          if (target.closest("button, a, input, textarea, select") !== null) return;
          listeners?.onPointerDown?.(event);
        },
      }}
    />
  );
}

function TaskCard({
  frame,
  place,
  wait,
  onRemove,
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
  column,
  onSend,
  onComplete,
  onReturn,
  queue,
}: {
  /** What dragging puts on the card's own element. */
  frame?: ComponentProps<"li"> | undefined;
  /** Its number in To do: 1 goes out next. */
  place?: number | undefined;
  /** Why it is not given out yet. */
  wait?: QueueWait | undefined;
  /** Takes a cancelled card off the board; absent where it cannot be. */
  onRemove?: (() => void) | undefined;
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
  /** The column the card stands in; Needs you keeps its actions on the card. */
  column: BoardColumn;
  onSend: (() => void) | undefined;
  onComplete?: (() => void) | undefined;
  /** Takes the card back to To do; absent where it cannot be. */
  onReturn?: (() => void) | undefined;
  /** Present on a card still waiting in To do that the user may edit. */
  queue?: QueueEditing | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [open, setOpen] = useState(false);
  const result = task.result.trim();
  const workSoFar = (task.workSoFar ?? "").trim();
  const finished = shownStatus !== "running";
  const inlineActions = column === "needs-you";
  // Grey until someone is on it, pulsing while they work, then needs you, failed or done.
  const cancelled =
    shownStatus === "stopped" && (task.cancelled === true || task.unfinished?.kind === "working");
  const unfinished = shownStatus === "stopped" ? task.unfinished : undefined;
  const tone = cancelled ? "idle" : taskStatusTone(shownStatus);
  // A card reads as the work it stands for, not as its latest step ("Review card #2").
  const { issue, rest } = splitIssueNumber(card?.title ?? task.title);
  // The branch is the member's current one, so it only says something while they are on this.
  const showBranch = shownStatus === "running" || shownStatus === "stopped";
  const waiting = task.queue !== undefined && isWaitingInQueue(task) ? task.queue : undefined;
  const send = task.status === "queued" ? onSend : undefined;
  const complete = shownStatus === "running" || shownStatus === "stopped" ? onComplete : undefined;
  const takeBack = shownStatus !== "completed" && shownStatus !== "queued" ? onReturn : undefined;
  const hasMenu =
    queue !== undefined ||
    onRemove !== undefined ||
    (!inlineActions && (send !== undefined || complete !== undefined || takeBack !== undefined));
  // The few words after the name: what the member holding the card is doing with it.
  const statusWord =
    unfinished !== undefined && task.cancelled !== true
      ? unfinished.kind === "blocked"
        ? gt("blocked")
        : unfinished.kind === "working"
          ? gt("not finished")
          : gt("no answer")
      : cancelled
        ? task.status === "running"
          ? gt("stopping")
          : gt("stopped")
        : tone === "running"
          ? column === "checking"
            ? gt("reviewing")
            : gt("working")
          : tone === "needs-you"
            ? gt("stopped")
            : tone === "failed"
              ? gt("failed")
              : tone === "done"
                ? gt("done")
                : null;
  const whoMayTake =
    waiting === undefined
      ? null
      : poolNames.length > 0
        ? gt("For {names}", { names: poolNames.map((name) => `@${name}`).join(", ") })
        : excludeNames.length > 0
          ? gt("Anyone except {names}", {
              names: excludeNames.map((name) => `@${name}`).join(", "),
            })
          : waiting !== undefined && waitsForHand({ queue: waiting })
            ? gt("Manager assigns")
            : gt("Any member");
  const waitText = waitingText(gt, wait);
  return (
    <li
      {...frame}
      className={cn(
        "rounded-lg border border-border bg-card px-3 py-2.5 shadow-xs",
        frame?.className,
      )}
      data-status={shownStatus}
    >
      <div className="flex min-h-5 items-center gap-1.5 text-3xs text-muted-foreground">
        {place === undefined ? null : (
          <span
            data-place={place}
            aria-label={gt("Number {place} in To do", { place })}
            className="me-0.5 text-xs font-semibold tabular-nums text-foreground"
          >
            {place}
          </span>
        )}
        {card === undefined ? null : <span className="font-mono">{`#${card.number}`}</span>}
        {card?.parent === undefined ? null : (
          <span className="min-w-0 truncate">
            {`↳ #${card.parent}`}
            {parentTitle === undefined ? null : ` ${parentTitle}`}
          </span>
        )}
        {card === undefined || card.children.length === 0 ? null : (
          <span>{gt("{count} sub-cards", { count: card.children.length })}</span>
        )}
        <span className="flex-1" />
        {hasMenu ? (
          <CardMenu
            title={rest}
            task={task}
            queue={queue}
            onSend={inlineActions ? undefined : send}
            sendLabel={gt("Send this task to {name}", { name: owner?.name ?? "" })}
            onComplete={inlineActions ? undefined : complete}
            onReturn={inlineActions ? undefined : takeBack}
            onRemove={onRemove}
          />
        ) : null}
      </div>
      <p
        className={cn(
          "mt-0.5 line-clamp-2 text-xs leading-snug",
          tone === "done" && "text-muted-foreground",
        )}
      >
        {issue === null ? null : (
          <span className="me-1 font-mono text-muted-foreground">{issue}</span>
        )}
        {rest}
      </p>
      <div className="mt-1 space-y-0.5 text-3xs text-muted-foreground empty:hidden">
        {waitText === null ? null : <p>{waitText}</p>}
        {unfinished?.note === undefined ? null : <p className="line-clamp-2">{unfinished.note}</p>}
        {task.returning === undefined ? null : (
          <p>
            <T>Goes to To do once the run has stopped</T>
          </p>
        )}
        {owner !== null && showBranch ? (
          <MemberBranch environmentId={environmentId} threadId={owner.threadId} />
        ) : null}
        {column === "checking" && from !== null ? (
          <p>{gt("Done by @{name}", { name: from.name })}</p>
        ) : null}
        {dependsOnTitles.length > 0 ? (
          <p>{gt("After {titles}", { titles: dependsOnTitles.join(", ") })}</p>
        ) : null}
        {task.expectedOutput === undefined ? null : (
          <p className="line-clamp-2">
            {gt("Expected: {output}", { output: task.expectedOutput })}
          </p>
        )}
        {task.parentTodoId === undefined ? null : (
          <p>{gt("Project to-do: {id}", { id: task.parentTodoId })}</p>
        )}
      </div>
      <div className="mt-2 flex min-w-0 items-center gap-1.5 text-3xs text-muted-foreground">
        <span
          role="img"
          aria-label={messages(STATUS_LABEL[shownStatus])}
          data-tone={tone}
          className={cn("size-2 shrink-0 rounded-full", statusDotClass(tone))}
        />
        {owner === null ? (
          <span className="flex min-w-0 flex-1 items-center gap-1.5">
            <span
              aria-hidden
              className="size-4 shrink-0 rounded-full border border-dashed border-muted-foreground/50"
            />
            <span className="truncate">{whoMayTake ?? gt("Nobody yet")}</span>
          </span>
        ) : (
          <span data-assignee className="flex min-w-0 flex-1 items-center gap-1.5">
            <AgentAvatar name={owner.name} color={owner.color} avatar={owner.avatar} size="xs" />
            <span className="truncate font-medium text-foreground">{owner.name}</span>
          </span>
        )}
        {waiting?.urgent === true ? (
          <span
            className={cn(
              "flex shrink-0 items-center gap-0.5",
              STATUS_PALETTE["needs-you"].textClass,
            )}
          >
            <StarIcon aria-hidden className="size-3 fill-current" />
            <T>Urgent</T>
          </span>
        ) : null}
        {statusWord === null ? null : (
          <span className={cn("shrink-0", STATUS_PALETTE[tone].textClass)}>{statusWord}</span>
        )}
      </div>
      {inlineActions && (send !== undefined || complete !== undefined || takeBack !== undefined) ? (
        <div className="mt-1.5 flex flex-wrap justify-end gap-1">
          {send === undefined ? null : (
            <Button
              aria-label={gt("Send this task to {name}", { name: owner?.name ?? "" })}
              size="micro"
              variant="outline"
              onClick={send}
            >
              <SendIcon className="size-3" />
              <T>Send</T>
            </Button>
          )}
          {complete === undefined ? null : (
            <Button
              aria-label={gt("Mark task as done")}
              size="micro"
              variant="outline"
              onClick={complete}
            >
              <CircleCheckIcon className="size-3" />
              <T>Mark done</T>
            </Button>
          )}
          {takeBack === undefined ? null : (
            <Button
              aria-label={gt("Take this card back to To do")}
              size="micro"
              variant="outline"
              onClick={takeBack}
            >
              <Undo2Icon className="size-3" />
              <T>Return</T>
            </Button>
          )}
        </div>
      ) : null}
      {finished && result.length > 0 ? (
        // What the member answered, folded to a few lines until opened.
        <Folded
          text={result}
          open={open}
          onToggle={() => setOpen((value) => !value)}
          showLabel={gt("Show answer")}
        />
      ) : null}
      {task.status === "stopped" && workSoFar.length > 0 ? (
        <Folded
          heading={gt("Work so far")}
          text={workSoFar}
          open={open}
          onToggle={() => setOpen((value) => !value)}
          showLabel={gt("Show work so far")}
        />
      ) : null}
    </li>
  );
}

/** One line saying what a waiting card waits for, or null when nothing keeps it. */
function waitingText(gt: ReturnType<typeof useGT>, wait: QueueWait | undefined): string | null {
  if (wait === undefined) return null;
  if (wait.kind === "after") {
    return gt("Waiting: {tasks} must finish first", { tasks: wait.tasks.join(", ") });
  }
  if (wait.kind === "held") return gt("Waiting: write in the team chat to start the team");
  const names = wait.names.join(", ");
  switch (wait.kind) {
    case "busy":
      return gt("Waiting: {names} busy", { names });
    case "paused":
      return gt("Waiting: {names} paused", { names });
    case "stopped":
      return gt("Waiting: {names} stopped", { names });
  }
}

function Folded({
  heading,
  text,
  open,
  onToggle,
  showLabel,
}: {
  heading?: string;
  text: string;
  open: boolean;
  onToggle: () => void;
  showLabel: string;
}) {
  const gt = useGT();
  return (
    <div className="mt-2 ps-4">
      {heading === undefined ? null : (
        <p className="text-4xs font-medium uppercase tracking-widest text-muted-foreground">
          {heading}
        </p>
      )}
      <p
        className={cn(
          "mt-1 whitespace-pre-wrap rounded-md bg-muted/50 px-2 py-1.5 text-3xs leading-relaxed text-muted-foreground",
          !open && "line-clamp-3",
        )}
      >
        {text}
      </p>
      <button
        type="button"
        aria-expanded={open}
        className="mt-1 flex items-center gap-0.5 text-4xs font-medium text-muted-foreground hover:text-foreground"
        onClick={onToggle}
      >
        {open ? gt("Show less") : showLabel}
        <ChevronDownIcon className={cn("size-3 transition-transform", open && "rotate-180")} />
      </button>
    </div>
  );
}

/** A card's edits: hand it out, who may take it, its place and urgency, done, return, remove. */
function CardMenu({
  title,
  task,
  queue,
  onSend,
  sendLabel,
  onComplete,
  onReturn,
  onRemove,
}: {
  title: string;
  task: WorkspaceTask;
  queue: QueueEditing | undefined;
  onSend: (() => void) | undefined;
  sendLabel: string;
  onComplete: (() => void) | undefined;
  onReturn: (() => void) | undefined;
  onRemove: (() => void) | undefined;
}) {
  const gt = useGT();
  return (
    <Menu>
      <MenuTrigger
        aria-label={gt("Actions for {title}", { title })}
        render={<Button size="icon-micro" variant="ghost" className="-me-1 shrink-0" />}
      >
        <MoreHorizontalIcon className="size-3.5" />
      </MenuTrigger>
      <MenuPopup align="end">
        {queue === undefined ? null : <QueueMenuItems task={task} queue={queue} />}
        {onSend === undefined ? null : (
          <MenuItem aria-label={sendLabel} onClick={onSend}>
            <SendIcon className="size-3.5" />
            <T>Send</T>
          </MenuItem>
        )}
        {onComplete === undefined ? null : (
          <MenuItem aria-label={gt("Mark task as done")} onClick={onComplete}>
            <CircleCheckIcon className="size-3.5" />
            <T>Mark done</T>
          </MenuItem>
        )}
        {onReturn === undefined ? null : (
          <MenuItem aria-label={gt("Take this card back to To do")} onClick={onReturn}>
            <Undo2Icon className="size-3.5" />
            <T>Return to To do</T>
          </MenuItem>
        )}
        {onRemove === undefined ? null : (
          <MenuItem
            variant="destructive"
            aria-label={gt("Remove this card from the board")}
            onClick={onRemove}
          >
            <Trash2Icon className="size-3.5" />
            <T>Remove</T>
          </MenuItem>
        )}
      </MenuPopup>
    </Menu>
  );
}

/** Send now, who may take it, move, urgent and remove, for a card waiting in To do. */
function QueueMenuItems({ task, queue }: { task: WorkspaceTask; queue: QueueEditing }) {
  const gt = useGT();
  const { members, onOps } = queue;
  const key = task.queue?.key ?? "";
  const index = queue.order.findIndex((candidate) => candidate.id === task.id);
  const pool = task.queue?.pool?.[0];
  const excluded = task.queue?.exclude?.[0];
  const whoValue =
    pool ?? (excluded !== undefined ? `except:${excluded}` : waitsForHand(task) ? "" : "any");
  // The member the card is for comes first, then whoever is free.
  const sendOrder = [...members].sort(
    (a, b) =>
      Number(b.id === pool) - Number(a.id === pool) ||
      Number(b.status === "idle") - Number(a.status === "idle"),
  );
  return (
    <>
      <MenuSub>
        <MenuSubTrigger aria-label={gt("Send {key} now to", { key })}>
          <SendIcon className="size-3.5" />
          <MenuItemLabel>
            <T>Send now to</T>
          </MenuItemLabel>
        </MenuSubTrigger>
        <MenuSubPopup>
          {sendOrder.length === 0 ? (
            <MenuItem disabled>
              <T>No members yet</T>
            </MenuItem>
          ) : (
            sendOrder.map((member) => (
              <MenuItem
                key={member.id}
                onClick={() => onOps([{ kind: "send", key, to: member.name }])}
              >
                <AgentAvatar
                  name={member.name}
                  color={member.color}
                  avatar={member.avatar}
                  size="xs"
                />
                @{member.name}
              </MenuItem>
            ))
          )}
        </MenuSubPopup>
      </MenuSub>
      <MenuSub>
        <MenuSubTrigger aria-label={gt("Who may take {key}", { key })}>
          <UsersIcon className="size-3.5" />
          <MenuItemLabel>
            <T>Who may take it</T>
          </MenuItemLabel>
        </MenuSubTrigger>
        <MenuSubPopup>
          <MenuRadioGroup
            value={whoValue}
            onValueChange={(value: string) => {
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
            {[
              { value: "", label: gt("Manager assigns") },
              ...(TEAM_AUTO_HANDOUT ? [{ value: "any", label: gt("Any member") }] : []),
              ...members.map((member) => ({ value: member.id, label: `@${member.name}` })),
              ...(TEAM_AUTO_HANDOUT
                ? members.map((member) => ({
                    value: `except:${member.id}`,
                    label: gt("Anyone except @{name}", { name: member.name }),
                  }))
                : []),
            ].map((option) => (
              <MenuRadioItem key={option.value} value={option.value} closeOnClick>
                <span className="flex-1 truncate">{option.label}</span>
                <MenuRadioItemIndicator />
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuSubPopup>
      </MenuSub>
      <MenuSeparator />
      <MenuItem
        aria-label={gt("Move {key} up", { key })}
        disabled={index <= 0}
        onClick={() => onOps([{ kind: "reorder", key, position: index }])}
      >
        <ArrowUpIcon className="size-3.5" />
        <T>Move up</T>
      </MenuItem>
      <MenuItem
        aria-label={gt("Move {key} down", { key })}
        disabled={index < 0 || index === queue.order.length - 1}
        onClick={() => onOps([{ kind: "reorder", key, position: index + 2 }])}
      >
        <ArrowDownIcon className="size-3.5" />
        <T>Move down</T>
      </MenuItem>
      <MenuItem
        aria-label={gt("Make {key} urgent", { key })}
        onClick={() => onOps([{ kind: "edit", key, urgent: task.queue?.urgent !== true }])}
      >
        <StarIcon className={cn("size-3.5", task.queue?.urgent === true && "fill-current")} />
        {task.queue?.urgent === true ? <T>Not urgent</T> : <T>Mark urgent</T>}
      </MenuItem>
      <MenuSeparator />
      <MenuItem
        variant="destructive"
        aria-label={gt("Remove {key} from the queue", { key })}
        onClick={() => onOps([{ kind: "remove", key }])}
      >
        <Trash2Icon className="size-3.5" />
        <T>Remove</T>
      </MenuItem>
    </>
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

/** Adds one card to To do: what to do, who may take it (manual unless picked) and urgency. */
function QueueAddForm({
  members,
  onSubmit,
  onClose,
}: {
  members: ReadonlyArray<WorkspaceAgent>;
  onSubmit: (ops: ReadonlyArray<QueueOp>) => void;
  onClose: () => void;
}) {
  const gt = useGT();
  const [title, setTitle] = useState("");
  const [memberId, setMemberId] = useState("");
  const [urgent, setUrgent] = useState(false);
  const member = members.find((candidate) => candidate.id === memberId);
  return (
    <form
      className="space-y-1.5 rounded-lg border border-border bg-card p-2 shadow-xs"
      onSubmit={(event) => {
        event.preventDefault();
        const task = title.trim();
        if (task === "") return;
        onSubmit([
          {
            kind: "add",
            key: queueKeyFromTitle(task),
            task,
            // Left on Manual, the card waits in To do until someone hands it out.
            ...(member !== undefined
              ? { to: [member.name] }
              : memberId === "any"
                ? { to: ["any"] }
                : {}),
            ...(urgent ? { urgent: true } : {}),
          },
        ]);
        setTitle("");
        setUrgent(false);
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") onClose();
      }}
    >
      <textarea
        autoFocus
        rows={2}
        aria-label={gt("Queue task")}
        className="w-full resize-none rounded-md border border-border bg-background px-2 py-1 text-xs outline-none focus-visible:ring-1 focus-visible:ring-ring focus-visible:ring-inset"
        placeholder={gt("What should a member do?")}
        value={title}
        onChange={(event) => setTitle(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && !event.shiftKey) {
            event.preventDefault();
            event.currentTarget.form?.requestSubmit();
          }
        }}
      />
      <div className="flex flex-wrap items-center gap-1.5">
        <select
          aria-label={gt("Queue member pool")}
          className="h-6 min-w-0 flex-1 rounded-md border border-border bg-background px-1 text-3xs"
          value={memberId}
          onChange={(event) => setMemberId(event.target.value)}
        >
          <option value="">{gt("Manager assigns")}</option>
          {TEAM_AUTO_HANDOUT ? <option value="any">{gt("Any member")}</option> : null}
          {members.map((option) => (
            <option key={option.id} value={option.id}>
              @{option.name}
            </option>
          ))}
        </select>
        <Button
          type="button"
          size="icon-micro"
          variant="ghost"
          aria-pressed={urgent}
          aria-label={gt("Urgent")}
          onClick={() => setUrgent((value) => !value)}
        >
          <StarIcon className={cn("size-3", urgent && "fill-current text-warning-foreground")} />
        </Button>
      </div>
      <div className="flex justify-end gap-1">
        <Button type="button" size="xs" variant="ghost" onClick={onClose}>
          <T>Cancel</T>
        </Button>
        <Button type="submit" size="xs" disabled={title.trim() === ""}>
          <T>Add</T>
        </Button>
      </div>
    </form>
  );
}
