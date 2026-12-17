import { msg, T, useGT, useMessages } from "gt-react";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  ChevronDownIcon,
  CircleCheckIcon,
  CircleSlashIcon,
  CircleXIcon,
  ClockIcon,
  ListChecksIcon,
  LoaderCircleIcon,
  PlusIcon,
  SendIcon,
  StarIcon,
  Trash2Icon,
} from "lucide-react";
import { useId, useState, type ComponentType, type ReactNode } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { AgentAvatar, SegmentedTabs } from "./WorkspaceChrome";
import { isWaitingInQueue, orderWaiting, type QueueOp } from "./taskQueue";
import type { WorkspaceAgent, WorkspaceTask } from "./types";

type Status = WorkspaceTask["status"];
type Filter = "all" | "queue" | "active" | "stopped" | "finished";

/** Sections top to bottom: what is moving first, finished work last. */
const STATUS_ORDER: ReadonlyArray<Status> = ["running", "queued", "stopped", "failed", "completed"];

const STATUS_LABEL: Readonly<Record<Status, string>> = {
  running: msg("In progress"),
  queued: msg("Waiting"),
  stopped: msg("Stopped"),
  failed: msg("Failed"),
  completed: msg("Done"),
};

const STATUS_ICON: Readonly<Record<Status, ComponentType<{ className?: string }>>> = {
  running: LoaderCircleIcon,
  queued: ClockIcon,
  stopped: CircleSlashIcon,
  failed: CircleXIcon,
  completed: CircleCheckIcon,
};

const STATUS_TONE: Readonly<Record<Status, string>> = {
  running: "text-primary",
  queued: "text-muted-foreground",
  stopped: "text-muted-foreground",
  failed: "text-destructive-foreground",
  completed: "text-success-foreground",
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
 * Stopped section and out of the Active count, until Continue resumes it.
 */
export function displayStatus(task: WorkspaceTask, stoppedTaskIds: ReadonlySet<string>): Status {
  return task.status === "running" && stoppedTaskIds.has(task.id) ? "stopped" : task.status;
}

/** Tasks whose member's run is actually going: running and not held stopped. */
export function isActiveTask(task: WorkspaceTask, stoppedTaskIds: ReadonlySet<string>): boolean {
  return displayStatus(task, stoppedTaskIds) === "running";
}

/** Above this many done tasks the section starts collapsed, so live work stays on screen. */
export const DONE_COLLAPSE_THRESHOLD = 20;

const sectionsKey = (prefix: string, teamId: string | null) =>
  teamId === null ? `${prefix}.team-tasks.sections` : `${prefix}.team-tasks.sections:${teamId}`;
const storageKeyFor = (teamId: string | null) => sectionsKey("ortres", teamId);
/** Where builds before the Ortres rename kept the choice; read once when the new key is empty. */
const legacyStorageKeyFor = (teamId: string | null) => sectionsKey("nexus", teamId);

/** Which status sections the user collapsed, per team; an absent status counts as open. */
export function readCollapsedSections(
  storage: Pick<Storage, "getItem"> | null,
  teamId: string | null,
): ReadonlySet<Status> {
  if (storage === null) return new Set();
  try {
    const raw =
      storage.getItem(storageKeyFor(teamId)) ?? storage.getItem(legacyStorageKeyFor(teamId));
    if (raw === null) return new Set();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(
      parsed.filter(
        (value): value is Status =>
          typeof value === "string" && (STATUS_ORDER as ReadonlyArray<string>).includes(value),
      ),
    );
  } catch {
    return new Set();
  }
}

export function writeCollapsedSections(
  storage: Pick<Storage, "setItem"> | null,
  teamId: string | null,
  collapsed: ReadonlySet<Status>,
): void {
  if (storage === null) return;
  try {
    storage.setItem(storageKeyFor(teamId), JSON.stringify([...collapsed]));
  } catch {
    // Storage full or blocked: the sections just start open next visit.
  }
}

function formatTime(value: string | null): string {
  if (value === null) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/**
 * A team's tasks: the work its deputy handed to members. Progress and filters on top, then the
 * tasks grouped by where they stand (in progress, waiting, stopped, failed, done), each with who
 * has it and, once finished, what they answered.
 */
export function TeamTasksPanel({
  teamId = null,
  stoppedTaskIds = new Set<string>(),
  tasks,
  members,
  deputyName,
  onSendTask,
  onCompleteTask,
  onQueueOps,
  managerId = null,
  readOnly = false,
}: {
  /** The team's id, so each team's collapsed sections are remembered separately. */
  teamId?: string | null;
  /** Tasks whose runs the user stopped and that wait for Continue (see stoppedTaskIds). */
  stoppedTaskIds?: ReadonlySet<string>;
  tasks: ReadonlyArray<WorkspaceTask>;
  members: ReadonlyArray<WorkspaceAgent>;
  deputyName: string | null;
  /** Sends a waiting task to its member's session. */
  onSendTask: (task: WorkspaceTask) => void;
  /** Marks a running or stopped task as completed so a stuck member is unblocked. */
  onCompleteTask?: ((task: WorkspaceTask) => void) | undefined;
  /** The user's queue edits; the same QueueOps the manager's tools apply. */
  onQueueOps?: ((ops: ReadonlyArray<QueueOp>) => void) | undefined;
  /** The team's manager; it does not take queue tasks. */
  managerId?: string | null;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const headingId = useId();
  const [filter, setFilter] = useState<Filter>("all");
  const [memberId, setMemberId] = useState<string | null>(null);
  // Sections the user collapsed, tagged with the team they belong to so switching teams
  // re-reads that team's remembered sections during render; absent means open.
  const [collapsedState, setCollapsedState] = useState<{
    teamId: string | null;
    collapsed: ReadonlySet<Status>;
  }>(() => ({
    teamId,
    collapsed: readCollapsedSections(
      typeof window === "undefined" ? null : window.localStorage,
      teamId,
    ),
  }));
  const collapsed =
    collapsedState.teamId === teamId
      ? collapsedState.collapsed
      : readCollapsedSections(typeof window === "undefined" ? null : window.localStorage, teamId);
  // Sections the user explicitly opened, so expanding a default-closed one sticks.
  const [expandedState, setExpandedState] = useState<{
    teamId: string | null;
    expanded: ReadonlySet<Status>;
  }>({ teamId, expanded: new Set() });
  const expanded = expandedState.teamId === teamId ? expandedState.expanded : new Set<Status>();

  const toggleSection = (status: Status, isCollapsed: boolean) => {
    const next = new Set(collapsed);
    if (isCollapsed) next.delete(status);
    else next.add(status);
    writeCollapsedSections(
      typeof window === "undefined" ? null : window.localStorage,
      teamId,
      next,
    );
    setCollapsedState({ teamId, collapsed: next });
    if (isCollapsed) {
      setExpandedState({ teamId, expanded: new Set(expanded).add(status) });
    }
  };
  const assigned = tasks.filter((task) => task.assignedBy !== undefined);
  if (assigned.length === 0) {
    return (
      <div className="grid min-h-0 flex-1 place-items-center p-8 text-center">
        <div className="max-w-xs">
          <ListChecksIcon className="mx-auto size-7 text-muted-foreground" />
          <p className="mt-2 text-xs font-medium">
            <T>No tasks handed out yet</T>
          </p>
          <p className="mt-1 text-3xs leading-relaxed text-muted-foreground">
            {deputyName === null
              ? gt("When the team's lead hands work to a member, it shows up here.")
              : gt("When @{name} hands work to a member, it shows up here.", {
                  name: deputyName,
                })}
          </p>
        </div>
      </div>
    );
  }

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
  const filtered = assigned.filter(
    (task) =>
      (memberId === null || task.agentId === memberId) &&
      (filter === "all" ||
        (filter === "queue" && isWaiting(task)) ||
        (filter === "active" && isActiveTask(task, stoppedTaskIds)) ||
        (filter === "stopped" && displayStatus(task, stoppedTaskIds) === "stopped") ||
        (filter === "finished" && isFinished(task))),
  );
  // The Queue tab lists tasks in the order they will be given out; the Tasks tab keeps its
  // status sections. A queued task from before queues existed goes after the managed ones.
  const shown =
    filter === "queue"
      ? [
          ...orderWaiting(filtered),
          ...filtered.filter((task) => isWaiting(task) && !isWaitingInQueue(task)),
        ]
      : filtered;
  const waitingForTeam = orderWaiting(assigned);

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
                className="h-full rounded-full bg-success transition-[width]"
                style={{ width: `${Math.round((done / assigned.length) * 100)}%` }}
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

      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-3 py-3">
        {shown.length === 0 ? (
          <p className="py-8 text-center text-3xs text-muted-foreground">
            {filter === "queue" ? (
              <T>Nothing is waiting in the queue.</T>
            ) : (
              <T>No tasks match this filter.</T>
            )}
          </p>
        ) : (
          STATUS_ORDER.map((status) => {
            const group = shown.filter((task) => displayStatus(task, stoppedTaskIds) === status);
            if (group.length === 0) return null;
            // In progress and waiting keep their order (the queue order for waiting).
            const ordered =
              status === "running" || status === "queued"
                ? group
                : [...group].sort(newestFinishedFirst);
            const Icon = STATUS_ICON[status];
            const label = messages(STATUS_LABEL[status]);
            // Done starts collapsed only when it is large; a choice the user made always wins.
            const startsCollapsed =
              status === "completed" && group.length > DONE_COLLAPSE_THRESHOLD;
            const isCollapsed = startsCollapsed
              ? collapsed.has(status) || !expanded.has(status)
              : collapsed.has(status);
            const regionId = `${headingId}-${status}`;
            return (
              <section key={status} aria-label={label}>
                <h3 id={regionId}>
                  <button
                    type="button"
                    aria-expanded={!isCollapsed}
                    aria-controls={`${regionId}-tasks`}
                    onClick={() => toggleSection(status, isCollapsed)}
                    className={cn(
                      "mb-1.5 flex items-center gap-1.5 rounded px-0.5 text-4xs font-semibold uppercase tracking-widest text-muted-foreground hover:text-foreground",
                      isCollapsed && "mb-0",
                    )}
                  >
                    <ChevronDownIcon
                      aria-hidden
                      className={cn("size-3 transition-transform", isCollapsed && "-rotate-90")}
                    />
                    <Icon className={cn("size-3", STATUS_TONE[status])} />
                    {label}
                    <span className="tabular-nums">{group.length}</span>
                  </button>
                </h3>
                {isCollapsed ? null : (
                  <ul id={`${regionId}-tasks`} className="space-y-1.5">
                    {ordered.map((task) => (
                      <TaskCard
                        key={task.id}
                        displayStatus={displayStatus(task, stoppedTaskIds)}
                        task={task}
                        // A queued task is held by the manager until a member takes it.
                        owner={isWaitingInQueue(task) ? null : (byId.get(task.agentId) ?? null)}
                        poolNames={(task.queue?.pool ?? []).flatMap((id) => {
                          const name = byId.get(id)?.name;
                          return name === undefined ? [] : [name];
                        })}
                        excludeNames={(task.queue?.exclude ?? []).flatMap((id) => {
                          const name = byId.get(id)?.name;
                          return name === undefined ? [] : [name];
                        })}
                        from={
                          task.assignedBy === undefined ? null : (byId.get(task.assignedBy) ?? null)
                        }
                        dependsOnTitles={(task.dependsOn ?? []).map(
                          (id) => titleById.get(id) ?? id,
                        )}
                        onSend={
                          readOnly || isWaitingInQueue(task) ? undefined : () => onSendTask(task)
                        }
                        onComplete={
                          readOnly || onCompleteTask === undefined
                            ? undefined
                            : () => onCompleteTask(task)
                        }
                        queueControls={
                          onQueueOps === undefined ||
                          readOnly ||
                          !isWaitingInQueue(task) ? undefined : (
                            <QueueControls
                              task={task}
                              queue={waitingForTeam}
                              members={members.filter((member) => member.id !== managerId)}
                              onOps={onQueueOps}
                            />
                          )
                        }
                      />
                    ))}
                  </ul>
                )}
              </section>
            );
          })
        )}
      </div>
    </div>
  );
}

function TaskCard({
  displayStatus: shownStatus,
  task,
  owner,
  poolNames,
  excludeNames,
  from,
  dependsOnTitles,
  onSend,
  onComplete,
  queueControls,
}: {
  /** The status the card shows; a held stopped run reads stopped, though its task is running. */
  displayStatus: Status;
  task: WorkspaceTask;
  owner: WorkspaceAgent | null;
  /** Who may take a queued task; empty means any member. */
  poolNames: ReadonlyArray<string>;
  /** Members excluded from a queued task; empty means nobody is excluded. */
  excludeNames: ReadonlyArray<string>;
  from: WorkspaceAgent | null;
  dependsOnTitles: ReadonlyArray<string>;
  onSend: (() => void) | undefined;
  onComplete?: (() => void) | undefined;
  /** The user's edit buttons for a task still waiting in the queue. */
  queueControls?: ReactNode;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const Icon = STATUS_ICON[shownStatus];
  const result = task.result.trim();
  const workSoFar = (task.workSoFar ?? "").trim();
  const finished = shownStatus !== "running";
  const time = formatTime(finished ? task.finishedAt : task.startedAt);
  return (
    <li className="rounded-xl border border-border bg-card px-3 py-2.5 shadow-xs">
      <div className="flex items-start gap-2.5">
        <Icon
          className={cn(
            "mt-0.5 size-4 shrink-0",
            STATUS_TONE[shownStatus],
            shownStatus === "running" &&
              "motion-safe:animate-status-spin motion-reduce:animate-none",
          )}
        />
        <div className="min-w-0 flex-1">
          <p className="line-clamp-2 text-xs leading-relaxed">{task.title}</p>
          <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-4xs text-muted-foreground">
            {owner === null ? null : (
              <span className="flex items-center gap-1 font-medium text-foreground">
                <AgentAvatar
                  name={owner.name}
                  color={owner.color}
                  avatar={owner.avatar}
                  size="xs"
                />
                @{owner.name}
              </span>
            )}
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
      </div>
      {queueControls}
      {finished && result.length > 0 ? (
        // What the member answered, folded to a few lines until opened.
        <div className="mt-2 ps-6.5">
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
        <div className="mt-2 ps-6.5">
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
            ...(member === undefined ? {} : { to: [member.name] }),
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
        <option value="">{gt("Any member")}</option>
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
    <div className="mt-2 flex flex-wrap items-center gap-1 ps-6.5 text-4xs">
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
          value={pool ?? (excluded === undefined ? "" : `except:${excluded}`)}
          onChange={(event) => {
            const value = event.target.value;
            const exceptMember = value.startsWith("except:")
              ? members.find((candidate) => candidate.id === value.slice("except:".length))
              : undefined;
            const member =
              exceptMember === undefined && value !== ""
                ? members.find((candidate) => candidate.id === value)
                : undefined;
            onOps([
              {
                kind: "edit",
                key,
                to: member === undefined ? [] : [member.name],
                exclude: exceptMember === undefined ? [] : [exceptMember.name],
              },
            ]);
          }}
        >
          <option value="">{gt("Any member")}</option>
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
