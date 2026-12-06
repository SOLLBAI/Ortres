import { msg, T, useGT, useMessages } from "gt-react";
import {
  ChevronDownIcon,
  CircleCheckIcon,
  CircleSlashIcon,
  CircleXIcon,
  ClockIcon,
  ListChecksIcon,
  LoaderCircleIcon,
  SendIcon,
} from "lucide-react";
import { useState, type ComponentType } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { AgentAvatar, SegmentedTabs } from "./WorkspaceChrome";
import { isWaitingInQueue } from "./taskQueue";
import type { WorkspaceAgent, WorkspaceTask } from "./types";

type Status = WorkspaceTask["status"];
type Filter = "all" | "active" | "finished";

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

const isActive = (task: WorkspaceTask) => task.status === "running" || task.status === "queued";

function formatTime(value: string | null): string {
  if (value === null) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/**
 * A team's tasks: the work its deputy handed to members. Progress and filters on top, then the
 * tasks grouped by where they stand (in progress, waiting, failed, done), each with who has it
 * and, once finished, what they answered.
 */
export function TeamTasksPanel({
  tasks,
  members,
  deputyName,
  onSendTask,
  readOnly = false,
}: {
  tasks: ReadonlyArray<WorkspaceTask>;
  members: ReadonlyArray<WorkspaceAgent>;
  deputyName: string | null;
  /** Sends a waiting task to its member's session. */
  onSendTask: (task: WorkspaceTask) => void;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [filter, setFilter] = useState<Filter>("all");
  const [memberId, setMemberId] = useState<string | null>(null);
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
  const active = assigned.filter(isActive).length;
  const shown = assigned.filter(
    (task) =>
      (memberId === null || task.agentId === memberId) &&
      (filter === "all" || (filter === "active") === isActive(task)),
  );

  return (
    <div
      className={cn("flex min-h-0 flex-1 flex-col", readOnly && "pointer-events-none opacity-60")}
    >
      <div className="shrink-0 space-y-2.5 border-b border-border px-3 py-3">
        <div className="flex flex-wrap items-center gap-3">
          <div className="min-w-40 flex-1">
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
            className="w-64 shrink-0"
            value={filter}
            onChange={setFilter}
            tabs={[
              { id: "all", label: gt("All"), badge: assigned.length },
              { id: "active", label: gt("Active"), badge: active },
              { id: "finished", label: gt("Finished"), badge: assigned.length - active },
            ]}
          />
        </div>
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
            <T>No tasks match this filter.</T>
          </p>
        ) : (
          STATUS_ORDER.map((status) => {
            const group = shown.filter((task) => task.status === status);
            if (group.length === 0) return null;
            const Icon = STATUS_ICON[status];
            return (
              <section key={status} aria-label={messages(STATUS_LABEL[status])}>
                <h3 className="mb-1.5 flex items-center gap-1.5 px-0.5 text-4xs font-semibold uppercase tracking-widest text-muted-foreground">
                  <Icon className={cn("size-3", STATUS_TONE[status])} />
                  {messages(STATUS_LABEL[status])}
                  <span className="tabular-nums">{group.length}</span>
                </h3>
                <ul className="space-y-1.5">
                  {group.map((task) => (
                    <TaskCard
                      key={task.id}
                      task={task}
                      // A queued task is held by the manager until a member takes it.
                      owner={isWaitingInQueue(task) ? null : (byId.get(task.agentId) ?? null)}
                      poolNames={(task.queue?.pool ?? []).flatMap((id) => {
                        const name = byId.get(id)?.name;
                        return name === undefined ? [] : [name];
                      })}
                      from={
                        task.assignedBy === undefined ? null : (byId.get(task.assignedBy) ?? null)
                      }
                      dependsOnTitles={(task.dependsOn ?? []).map((id) => titleById.get(id) ?? id)}
                      onSend={
                        readOnly || isWaitingInQueue(task) ? undefined : () => onSendTask(task)
                      }
                    />
                  ))}
                </ul>
              </section>
            );
          })
        )}
      </div>
    </div>
  );
}

function TaskCard({
  task,
  owner,
  poolNames,
  from,
  dependsOnTitles,
  onSend,
}: {
  task: WorkspaceTask;
  owner: WorkspaceAgent | null;
  /** Who may take a queued task; empty means any member. */
  poolNames: ReadonlyArray<string>;
  from: WorkspaceAgent | null;
  dependsOnTitles: ReadonlyArray<string>;
  onSend: (() => void) | undefined;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const Icon = STATUS_ICON[task.status];
  const result = task.result.trim();
  const workSoFar = (task.workSoFar ?? "").trim();
  const finished = !isActive(task);
  const time = formatTime(finished ? task.finishedAt : task.startedAt);
  return (
    <li className="rounded-xl border border-border bg-card px-3 py-2.5 shadow-xs">
      <div className="flex items-start gap-2.5">
        <Icon
          className={cn(
            "mt-0.5 size-4 shrink-0",
            STATUS_TONE[task.status],
            task.status === "running" && "animate-spin",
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
                    ? gt("Any member")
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
      </div>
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
