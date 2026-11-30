/* oxlint-disable shadcn/no-arbitrary-values -- Calendar cells and status dots use tone colors. */
import { useAtomValue } from "@effect/atom-react";
import type { Task, TaskPhase, TaskPriority, TaskStatus } from "@t3tools/contracts";
import {
  CalendarIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  CircleCheckIcon,
  CircleDashedIcon,
  CircleDotIcon,
  CirclePauseIcon,
  CircleXIcon,
  TriangleAlertIcon,
} from "lucide-react";
import { msg, T, useGT, useMessages } from "gt-react";
import { useState } from "react";

import { useProjects } from "~/state/entities";
import { serverEnvironment } from "~/state/server";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { SidebarInset } from "../ui/sidebar";
import { WorkspacePageHeader } from "../WorkspacePageHeader";
import { TaskViewTabs } from "./TaskViewTabs";

/**
 * All eight statuses get both a colour and an icon, so a status never depends on
 * colour alone. Tones match the task board so the two pages read as one system.
 */
const STATUS_META: ReadonlyArray<{
  status: TaskStatus;
  label: string;
  tone: string;
  icon: typeof CircleDotIcon;
}> = [
  { status: "backlog", label: msg("Backlog"), tone: "#8b98b8", icon: CircleDashedIcon },
  { status: "todo", label: msg("To do"), tone: "#7c9cff", icon: CircleDotIcon },
  { status: "in_progress", label: msg("In progress"), tone: "#40c4ff", icon: CircleDotIcon },
  { status: "in_review", label: msg("In review"), tone: "#b085ff", icon: CircleDotIcon },
  { status: "blocked", label: msg("Blocked"), tone: "#ffb02e", icon: CirclePauseIcon },
  { status: "failed", label: msg("Failed"), tone: "#ff5c5c", icon: CircleXIcon },
  { status: "completed", label: msg("Completed"), tone: "#53d69a", icon: CircleCheckIcon },
  { status: "cancelled", label: msg("Cancelled"), tone: "#6b7590", icon: CircleDashedIcon },
];

const PRIORITY_COLOR: Readonly<Record<TaskPriority, string>> = {
  critical: "#ff5c5c",
  high: "#ff8a65",
  medium: "#f2b84b",
  low: "#8b98b8",
};

const PHASE_ORDER: ReadonlyArray<TaskPhase> = [
  "planning",
  "implementation",
  "testing",
  "review",
  "completion",
  "unscheduled",
];

const VIEWS = ["month", "agenda"] as const;
type CalendarView = (typeof VIEWS)[number];

const WEEKDAY_LABELS = [
  msg("Mon"),
  msg("Tue"),
  msg("Wed"),
  msg("Thu"),
  msg("Fri"),
  msg("Sat"),
  msg("Sun"),
] as const;

interface Project {
  readonly id: string;
  readonly environmentId: string;
  readonly title: string;
}

const startOfDay = (date: Date) => new Date(date.getFullYear(), date.getMonth(), date.getDate());

const addDays = (date: Date, days: number) => {
  const next = startOfDay(date);
  next.setDate(next.getDate() + days);
  return next;
};

const isSameDay = (left: Date, right: Date) =>
  left.getFullYear() === right.getFullYear() &&
  left.getMonth() === right.getMonth() &&
  left.getDate() === right.getDate();

/** Monday-first weeks, so a Sunday task lands on the last column not the first. */
const startOfWeek = (date: Date) => {
  const day = startOfDay(date);
  const offset = (day.getDay() + 6) % 7;
  return addDays(day, -offset);
};

const startOfMonth = (date: Date) => new Date(date.getFullYear(), date.getMonth(), 1);

/** The six Monday-anchored weeks that cover a month, so the grid never ragged. */
const monthGrid = (date: Date) => {
  const first = startOfWeek(startOfMonth(date));
  return Array.from({ length: 42 }, (_, index) => addDays(first, index));
};

const formatTime = (value: string) => {
  const parsed = new Date(value);
  if (Number.isNaN(parsed.getTime())) return null;
  return parsed.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
};

const formatDayHeading = (date: Date) =>
  date.toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" });

const formatMonthHeading = (date: Date) =>
  date.toLocaleDateString([], { month: "long", year: "numeric" });

const StatusDot = ({ status }: { status: TaskStatus }) => {
  const meta = STATUS_META.find((entry) => entry.status === status);
  if (meta === undefined) return null;
  const Icon = meta.icon;
  return (
    <span
      className="inline-flex size-3.5 shrink-0 items-center justify-center rounded-full"
      style={{ backgroundColor: `${meta.tone}22`, color: meta.tone }}
      aria-label={meta.label}
    >
      <Icon className="size-2.5" aria-hidden />
    </span>
  );
};

const PriorityDot = ({ priority }: { priority: TaskPriority }) => (
  <span
    className="size-1.5 shrink-0 rounded-full"
    style={{ backgroundColor: PRIORITY_COLOR[priority] }}
    aria-hidden
  />
);

const EventChip = ({
  task,
  onSelect,
  compact,
}: {
  task: Task;
  onSelect: (task: Task) => void;
  compact?: boolean;
}) => {
  const meta = STATUS_META.find((entry) => entry.status === task.status);
  const time = task.scheduledStart === undefined ? null : formatTime(task.scheduledStart);
  return (
    <button
      type="button"
      onClick={(event) => {
        event.stopPropagation();
        onSelect(task);
      }}
      aria-label={`${task.title} (${meta?.label ?? task.status})${task.assignedAgent ? `, ${task.assignedAgent}` : ""}`}
      className={`flex w-full items-center gap-1.5 rounded-[4px] border-l-2 bg-white/[0.04] px-1.5 text-left transition-colors hover:bg-white/[0.08] ${
        compact ? "py-[3px]" : "py-1"
      }`}
      style={{ borderLeftColor: meta?.tone ?? "#8b98b8" }}
    >
      <StatusDot status={task.status} />
      <span className="min-w-0 flex-1 truncate text-[11px] leading-tight text-muted-foreground">
        {task.title}
      </span>
      {time !== null ? (
        <span className="shrink-0 text-[10px] tabular-nums text-muted-foreground">{time}</span>
      ) : null}
      <PriorityDot priority={task.priority} />
    </button>
  );
};

export function TaskCalendarPage() {
  const gt = useGT();
  const m = useMessages();
  const projects = useProjects();
  // No project switcher on this page yet, so the first project is the scope.
  const project: Project | null = projects[0] ?? null;

  const tasksQuery = useAtomValue(
    serverEnvironment.tasksLive({
      environmentId: (project?.environmentId ?? "") as never,
      input: { projectId: (project?.id ?? "") as never },
    }) as never,
  ) as { data?: { tasks: ReadonlyArray<Task> } };
  const tasks = tasksQuery.data?.tasks ?? [];

  const [view, setView] = useState<CalendarView>("month");
  const [cursor, setCursor] = useState(() => new Date());
  const [selectedTask, setSelectedTask] = useState<Task | null>(null);
  const [search, setSearch] = useState("");
  const [statusFilter, setStatusFilter] = useState<TaskStatus | "all">("all");
  const [agentFilter, setAgentFilter] = useState("all");
  const [showUnscheduled, setShowUnscheduled] = useState(true);

  // A lazy initializer, not a memo: the value is fixed for the mount.
  const [today] = useState(() => startOfDay(new Date()));

  const agents = Array.from(
    new Set(tasks.map((task) => task.assignedAgent).filter(Boolean)),
  ).sort() as string[];

  const needle = search.trim().toLowerCase();
  const filtered = tasks.filter((task) => {
    if (statusFilter !== "all" && task.status !== statusFilter) return false;
    if (agentFilter !== "all" && task.assignedAgent !== agentFilter) return false;
    if (needle !== "" && !task.title.toLowerCase().includes(needle)) return false;
    return true;
  });

  /** A task with no start is not on the calendar; the panel owns it instead. */
  const scheduled = filtered.filter((task) => task.scheduledStart !== undefined);
  const unscheduled = filtered
    .filter((task) => task.scheduledStart === undefined)
    .sort((left, right) => {
      const leftOrder = PHASE_ORDER.indexOf(left.phase);
      const rightOrder = PHASE_ORDER.indexOf(right.phase);
      return leftOrder - rightOrder || right.priority.localeCompare(left.priority);
    });

  const overview = {
    total: filtered.length,
    scheduled: scheduled.length,
    unscheduled: unscheduled.length,
    inProgress: filtered.filter((task) => task.status === "in_progress").length,
    blocked: filtered.filter((task) => task.status === "blocked").length,
    failed: filtered.filter((task) => task.status === "failed").length,
    completed: filtered.filter((task) => task.status === "completed").length,
  };

  const onDay = (date: Date) => {
    const dayStart = startOfDay(date).getTime();
    const dayEnd = dayStart + 24 * 60 * 60 * 1000;
    return scheduled.filter((task) => {
      const start = new Date(task.scheduledStart as string).getTime();
      const end = task.scheduledEnd === undefined ? start : new Date(task.scheduledEnd).getTime();
      // An overlap test, so a task spanning midnight still shows on both days.
      return (
        start < dayEnd &&
        (end > dayStart || (Number.isNaN(end) && start >= dayStart && start < dayEnd))
      );
    });
  };

  const monthDays = monthGrid(cursor);

  const goToday = () => setCursor(new Date());
  const step = (direction: -1 | 1) => {
    setCursor((current) =>
      view === "month"
        ? new Date(current.getFullYear(), current.getMonth() + direction, 1)
        : addDays(current, direction),
    );
  };

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden">
      <WorkspacePageHeader>
        <div className="flex flex-wrap items-center gap-2">
          <CalendarIcon className="size-4 text-muted-foreground" aria-hidden />
          <h1 className="text-sm font-medium text-foreground">
            <T>Task calendar</T>
          </h1>
          <TaskViewTabs />
          <span className="text-xs text-muted-foreground">
            {view === "month" ? formatMonthHeading(cursor) : formatDayHeading(cursor)}
          </span>
        </div>
      </WorkspacePageHeader>

      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-hidden p-3">
        {/* Toolbar */}
        <div className="flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-1">
            <Button
              variant="outline"
              size="sm"
              onClick={() => step(-1)}
              aria-label={gt("Previous")}
            >
              <ChevronLeftIcon className="size-4" />
            </Button>
            <Button variant="outline" size="sm" onClick={goToday}>
              <T>Today</T>
            </Button>
            <Button variant="outline" size="sm" onClick={() => step(1)} aria-label={gt("Next")}>
              <ChevronRightIcon className="size-4" />
            </Button>
          </div>

          <div className="flex items-center gap-1 rounded-md border border-white/10 p-0.5">
            {VIEWS.map((entry) => (
              <button
                key={entry}
                type="button"
                onClick={() => setView(entry)}
                className={`rounded px-2 py-1 text-xs capitalize transition-colors ${
                  view === entry
                    ? "bg-white/10 text-foreground"
                    : "text-muted-foreground hover:text-muted-foreground"
                }`}
              >
                {entry === "month" ? <T>Month</T> : <T>Agenda</T>}
              </button>
            ))}
          </div>

          <Input
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            placeholder={gt("Search tasks")}
            className="h-8 w-40"
          />

          <Select
            value={statusFilter}
            onValueChange={(value) => setStatusFilter(value as TaskStatus | "all")}
          >
            <SelectTrigger className="h-8 w-32">
              <SelectValue placeholder={gt("Status")} />
            </SelectTrigger>
            <SelectPopup>
              <SelectItem value="all">
                <T>All statuses</T>
              </SelectItem>
              {STATUS_META.map((entry) => (
                <SelectItem key={entry.status} value={entry.status}>
                  {entry.label}
                </SelectItem>
              ))}
            </SelectPopup>
          </Select>

          <Select value={agentFilter} onValueChange={(value) => setAgentFilter(value ?? "all")}>
            <SelectTrigger className="h-8 w-32">
              <SelectValue placeholder={gt("Agent")} />
            </SelectTrigger>
            <SelectPopup>
              <SelectItem value="all">
                <T>All agents</T>
              </SelectItem>
              {agents.map((agent) => (
                <SelectItem key={agent} value={agent}>
                  {agent}
                </SelectItem>
              ))}
            </SelectPopup>
          </Select>

          {project !== null ? (
            <span className="ml-auto text-xs text-muted-foreground">{project.title}</span>
          ) : null}
        </div>

        {/* Overview dashboard */}
        <div className="flex flex-wrap gap-2">
          {[
            { label: msg("Total"), value: overview.total },
            { label: msg("Scheduled"), value: overview.scheduled },
            { label: msg("In progress"), value: overview.inProgress },
            { label: msg("Blocked"), value: overview.blocked },
            { label: msg("Failed"), value: overview.failed },
            { label: msg("Completed"), value: overview.completed },
          ].map((metric) => (
            <button
              key={metric.label}
              type="button"
              onClick={() =>
                setStatusFilter((current) =>
                  current === "all" ? (metric.label as TaskStatus) : "all",
                )
              }
              className="flex min-w-[86px] flex-col rounded-md border border-white/10 bg-white/[0.02] px-2.5 py-1.5 text-left transition-colors hover:bg-white/[0.06]"
            >
              <span className="text-[10px] uppercase tracking-wide text-muted-foreground">
                {metric.label}
              </span>
              <span className="text-sm font-medium tabular-nums text-foreground">
                {metric.value}
              </span>
            </button>
          ))}
        </div>

        <div className="flex min-h-0 flex-1 gap-3">
          {/* Main calendar */}
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            {view === "month" ? (
              <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-md border border-white/10">
                <div className="grid grid-cols-7 border-b border-white/10">
                  {WEEKDAY_LABELS.map((label) => (
                    <div
                      key={label}
                      className="px-2 py-1.5 text-[10px] uppercase tracking-wide text-muted-foreground"
                    >
                      {m(label)}
                    </div>
                  ))}
                </div>
                <div className="grid min-h-0 flex-1 auto-rows-fr grid-cols-7 grid-rows-6">
                  {monthDays.map((day) => {
                    const dayTasks = onDay(day);
                    const isToday = isSameDay(day, today);
                    const outside = day.getMonth() !== cursor.getMonth();
                    return (
                      <div
                        key={day.toISOString()}
                        className={`min-h-0 overflow-hidden border-b border-r border-white/5 p-1 ${
                          outside ? "bg-white/[0.015]" : ""
                        }`}
                      >
                        <div className="mb-1 flex items-center justify-between">
                          <span
                            className={`text-[11px] tabular-nums ${
                              isToday
                                ? "rounded-full bg-info px-1.5 font-medium text-info-foreground"
                                : "text-muted-foreground"
                            }`}
                          >
                            {day.getDate()}
                          </span>
                        </div>
                        <div className="flex flex-col gap-0.5">
                          {dayTasks.slice(0, 3).map((task) => (
                            <EventChip
                              key={task.id}
                              task={task}
                              onSelect={setSelectedTask}
                              compact
                            />
                          ))}
                          {dayTasks.length > 3 ? (
                            <span className="px-1 text-[10px] text-muted-foreground">
                              {gt("+{count} more", { count: dayTasks.length - 3 })}
                            </span>
                          ) : null}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ) : (
              <div className="min-h-0 flex-1 overflow-y-auto rounded-md border border-white/10">
                {scheduled.length === 0 ? (
                  <div className="p-6 text-center text-xs text-muted-foreground">
                    <T>No scheduled tasks in this project yet.</T>
                  </div>
                ) : (
                  <div className="flex flex-col">
                    {Array.from(
                      scheduled.reduce((groups, task) => {
                        const key = startOfDay(
                          new Date(task.scheduledStart as string),
                        ).toDateString();
                        const list = groups.get(key) ?? [];
                        list.push(task);
                        groups.set(key, list);
                        return groups;
                      }, new Map<string, Array<Task>>()),
                    ).map(([key, dayTasks]) => (
                      <div key={key} className="border-b border-white/5 last:border-b-0">
                        <div className="sticky top-0 z-10 bg-[#0d1117]/95 px-3 py-1.5 text-[11px] font-medium text-foreground backdrop-blur">
                          {formatDayHeading(new Date(key))}
                        </div>
                        <div className="flex flex-col gap-1 p-2">
                          {dayTasks.map((task) => (
                            <EventChip key={task.id} task={task} onSelect={setSelectedTask} />
                          ))}
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>

          {/* Unscheduled panel */}
          {showUnscheduled ? (
            <aside className="flex w-64 shrink-0 flex-col overflow-hidden rounded-md border border-white/10 bg-white/[0.015]">
              <div className="flex items-center justify-between border-b border-white/10 px-2.5 py-2">
                <button
                  type="button"
                  onClick={() => setShowUnscheduled((open) => !open)}
                  aria-expanded={showUnscheduled}
                  className="text-[11px] font-medium uppercase tracking-wide text-muted-foreground transition-colors hover:text-foreground"
                >
                  <T>Unscheduled</T>
                </button>
                <span className="rounded bg-white/5 px-1.5 text-[10px] tabular-nums text-muted-foreground">
                  {unscheduled.length}
                </span>
              </div>
              <div className="min-h-0 flex-1 overflow-y-auto p-2">
                {unscheduled.length === 0 ? (
                  <p className="px-1 py-2 text-[11px] text-muted-foreground">
                    <T>Every task has a place on the calendar.</T>
                  </p>
                ) : (
                  <div className="flex flex-col gap-1">
                    {unscheduled.map((task) => (
                      <EventChip key={task.id} task={task} onSelect={setSelectedTask} compact />
                    ))}
                  </div>
                )}
              </div>
            </aside>
          ) : null}

          {/* Details drawer */}
          {selectedTask !== null ? (
            <aside className="flex w-72 shrink-0 flex-col overflow-hidden rounded-md border border-white/10 bg-white/[0.02]">
              <div className="flex items-start justify-between gap-2 border-b border-white/10 px-3 py-2.5">
                <div className="min-w-0">
                  <h2 className="truncate text-[13px] font-medium text-foreground">
                    {selectedTask.title}
                  </h2>
                  <p className="mt-0.5 flex items-center gap-1.5 text-[11px] text-muted-foreground">
                    <StatusDot status={selectedTask.status} />
                    {STATUS_META.find((entry) => entry.status === selectedTask.status)?.label ??
                      selectedTask.status}
                    <PriorityDot priority={selectedTask.priority} />
                  </p>
                </div>
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => setSelectedTask(null)}
                  aria-label={gt("Close")}
                >
                  <CircleXIcon className="size-4" />
                </Button>
              </div>
              <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-3 text-[11px] text-foreground">
                {selectedTask.description === "" ? null : (
                  <p className="whitespace-pre-wrap leading-relaxed">{selectedTask.description}</p>
                )}

                <div className="space-y-1">
                  <Row
                    label={msg("Assigned agent")}
                    value={selectedTask.assignedAgent ?? gt("Unassigned")}
                  />
                  <Row
                    label={msg("Scheduled")}
                    value={
                      selectedTask.scheduledStart === undefined
                        ? "Not scheduled"
                        : `${formatTime(selectedTask.scheduledStart) ?? ""}${
                            selectedTask.scheduledEnd === undefined
                              ? ""
                              : ` – ${formatTime(selectedTask.scheduledEnd) ?? ""}`
                          }`
                    }
                  />
                  <Row label={msg("Phase")} value={selectedTask.phase.replace(/_/g, " ")} />
                  {selectedTask.dueAt === undefined ? null : (
                    <Row
                      label={msg("Due")}
                      value={new Date(selectedTask.dueAt).toLocaleDateString()}
                    />
                  )}
                  {selectedTask.progress === undefined ? null : (
                    <Row label={msg("Progress")} value={`${selectedTask.progress}%`} />
                  )}
                </div>

                {selectedTask.blockedReason !== undefined && selectedTask.blockedReason !== "" ? (
                  <div className="rounded border border-warning bg-warning-surface p-2">
                    <p className="flex items-center gap-1.5 font-medium text-warning">
                      <TriangleAlertIcon className="size-3" aria-hidden />
                      <T>Blocked</T>
                    </p>
                    <p className="mt-1 text-warning">{selectedTask.blockedReason}</p>
                  </div>
                ) : null}

                <section>
                  <h3 className="mb-1 text-[10px] uppercase tracking-wide text-muted-foreground">
                    <T>Dependencies</T>
                  </h3>
                  {selectedTask.dependencies.length === 0 ? (
                    <p className="text-muted-foreground">
                      <T>None</T>
                    </p>
                  ) : (
                    <ul className="space-y-1">
                      {selectedTask.dependencies.map((dependencyId) => {
                        const dependency = tasks.find((task) => task.id === dependencyId);
                        return (
                          <li key={dependencyId} className="flex items-center gap-1.5 truncate">
                            {dependency === undefined ? (
                              <CircleDashedIcon
                                className="size-3 shrink-0 text-muted-foreground"
                                aria-hidden
                              />
                            ) : (
                              <StatusDot status={dependency.status} />
                            )}
                            <span className="truncate">{dependency?.title ?? dependencyId}</span>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </section>

                <section>
                  <h3 className="mb-1 text-[10px] uppercase tracking-wide text-muted-foreground">
                    <T>Subtasks</T>
                  </h3>
                  {(() => {
                    const children = tasks.filter((task) => task.parentTaskId === selectedTask.id);
                    if (children.length === 0)
                      return (
                        <p className="text-muted-foreground">
                          <T>None</T>
                        </p>
                      );
                    return (
                      <ul className="space-y-1">
                        {children.map((child) => (
                          <li key={child.id} className="flex items-center gap-1.5 truncate">
                            <StatusDot status={child.status} />
                            <span className="truncate">{child.title}</span>
                          </li>
                        ))}
                      </ul>
                    );
                  })()}
                </section>

                <section>
                  <h3 className="mb-1 text-[10px] uppercase tracking-wide text-muted-foreground">
                    <T>Execution history</T>
                  </h3>
                  {selectedTask.updates.length === 0 ? (
                    <p className="text-muted-foreground">
                      <T>No updates yet.</T>
                    </p>
                  ) : (
                    <ol className="space-y-1.5">
                      {selectedTask.updates.slice(-12).map((update) => (
                        <li key={update.id} className="flex gap-2">
                          <span
                            className="mt-1 size-1.5 shrink-0 rounded-full bg-muted-foreground"
                            aria-hidden
                          />
                          <span className="min-w-0">
                            <span className="block truncate text-foreground">{update.message}</span>
                            <span className="text-[10px] text-muted-foreground">
                              {new Date(update.at).toLocaleString()}
                              {update.actor.label ? `, ${update.actor.label}` : ""}
                            </span>
                          </span>
                        </li>
                      ))}
                    </ol>
                  )}
                </section>
              </div>
            </aside>
          ) : null}
        </div>
      </div>
    </SidebarInset>
  );
}

const Row = ({ label, value }: { label: string; value: string }) => (
  <div className="flex items-baseline justify-between gap-2">
    <span className="text-muted-foreground">{label}</span>
    <span className="truncate text-right text-muted-foreground">{value}</span>
  </div>
);
