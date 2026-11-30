/* oxlint-disable shadcn/no-arbitrary-values -- Task columns use status tone colors for priority and progress. */
import { useAtomValue } from "@effect/atom-react";
import type { Task, TaskPhase, TaskPriority, TaskStatus } from "@t3tools/contracts";
import {
  CircleCheckIcon,
  CircleDashedIcon,
  CircleDotIcon,
  CirclePauseIcon,
  CornerDownRightIcon,
  PlusIcon,
  Trash2Icon,
} from "lucide-react";
import { msg, T, useGT } from "gt-react";
import { useState } from "react";

import { isElectron } from "~/env";
import { useProjects } from "~/state/entities";
import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { SidebarInset } from "../ui/sidebar";
import { Textarea } from "../ui/textarea";
import { WorkspacePageHeader } from "../WorkspacePageHeader";
import { TaskViewTabs } from "./TaskViewTabs";

const COLUMNS: ReadonlyArray<{
  status: TaskStatus;
  label: string;
  tone: string;
  icon: typeof CircleDotIcon;
}> = [
  { status: "backlog", label: msg("Backlog"), tone: "#8b98b8", icon: CircleDashedIcon },
  { status: "todo", label: msg("To do"), tone: "#7c9cff", icon: CircleDotIcon },
  { status: "in_progress", label: msg("In progress"), tone: "#40c4ff", icon: CircleDotIcon },
  { status: "in_review", label: msg("In review"), tone: "#b085ff", icon: CircleDotIcon },
  { status: "blocked", label: msg("Blocked"), tone: "#ff6b7a", icon: CirclePauseIcon },
  { status: "completed", label: msg("Completed"), tone: "#53d69a", icon: CircleCheckIcon },
];

const PRIORITIES: ReadonlyArray<{ value: TaskPriority; label: string; color: string }> = [
  { value: "critical", label: msg("Critical"), color: "#ff5c5c" },
  { value: "high", label: msg("High"), color: "#ff8a65" },
  { value: "medium", label: msg("Medium"), color: "#f2b84b" },
  { value: "low", label: msg("Low"), color: "#8b98b8" },
];

const PHASES: ReadonlyArray<TaskPhase> = [
  "planning",
  "implementation",
  "testing",
  "review",
  "completion",
  "unscheduled",
];

interface Project {
  readonly id: string;
  readonly environmentId: string;
  readonly title: string;
}

function PriorityDot({ priority }: { priority: TaskPriority }) {
  const color = PRIORITIES.find((entry) => entry.value === priority)?.color ?? "#8b98b8";
  return <span className="size-1.5 shrink-0 rounded-full" style={{ backgroundColor: color }} />;
}

function TaskCard({
  task,
  selected,
  onClick,
}: {
  task: Task;
  selected: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className={
        selected
          ? "w-full rounded-lg border border-[#5b8cff]/60 bg-[#5b8cff]/10 p-2.5 text-left"
          : "w-full rounded-lg border border-border bg-card p-2.5 text-left hover:border-border/80 hover:bg-accent/40"
      }
      onClick={onClick}
    >
      <div className="flex items-start gap-1.5">
        <PriorityDot priority={task.priority} />
        <span className="min-w-0 flex-1 text-xs font-medium leading-snug">{task.title}</span>
      </div>
      {task.assignedAgent ? (
        <p className="mt-1.5 flex items-center gap-1 truncate text-3xs text-muted-foreground">
          <CornerDownRightIcon className="size-3 shrink-0" />
          {task.assignedAgent}
        </p>
      ) : null}
      <div className="mt-2 flex items-center gap-2 text-3xs text-muted-foreground">
        <span className="capitalize">{task.phase.replace("_", " ")}</span>
        {task.dependencies.length > 0 ? <span>{task.dependencies.length} deps</span> : null}
        <span className="ml-auto">{task.progress ?? 0}%</span>
      </div>
      <div className="mt-1 h-1 overflow-hidden rounded-full bg-muted">
        <div
          className="h-full rounded-full bg-[#5b8cff]"
          style={{ width: `${task.progress ?? 0}%` }}
        />
      </div>
    </button>
  );
}

function CreateTaskDialog({
  onClose,
  onCreate,
}: {
  onClose: () => void;
  onCreate: (input: {
    title: string;
    description: string;
    priority: TaskPriority;
    phase: TaskPhase;
    assignedAgent: string;
    status: TaskStatus;
  }) => void;
}) {
  const gt = useGT();
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [priority, setPriority] = useState<TaskPriority>("medium");
  const [phase, setPhase] = useState<TaskPhase>("implementation");
  const [agent, setAgent] = useState("");
  const [status, setStatus] = useState<TaskStatus>("todo");

  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogPopup className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>
            <T>Create task</T>
          </DialogTitle>
          <DialogDescription>
            <T>Add work to the project task list and assign it to an agent label.</T>
          </DialogDescription>
        </DialogHeader>
        <div className="grid gap-3">
          <Input
            aria-label={gt("Task title")}
            placeholder={gt("Task title")}
            value={title}
            onValueChange={setTitle}
          />
          <Textarea
            placeholder={gt("What needs to happen?")}
            value={description}
            onChange={(event) => setDescription(event.target.value)}
            className="min-h-20"
          />
          <div className="grid grid-cols-2 gap-2">
            <Select
              value={priority}
              onValueChange={(value) => value && setPriority(value as TaskPriority)}
            >
              <SelectTrigger>
                <SelectValue>{priority}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {PRIORITIES.map((entry) => (
                  <SelectItem key={entry.value} value={entry.value}>
                    {entry.label}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
            <Select value={phase} onValueChange={(value) => value && setPhase(value as TaskPhase)}>
              <SelectTrigger>
                <SelectValue>{phase}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {PHASES.map((entry) => (
                  <SelectItem key={entry} value={entry}>
                    {entry.replace("_", " ")}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
            <Input
              aria-label={gt("Assigned agent")}
              placeholder={gt("Assigned agent")}
              value={agent}
              onValueChange={setAgent}
            />
            <Select
              value={status}
              onValueChange={(value) => value && setStatus(value as TaskStatus)}
            >
              <SelectTrigger>
                <SelectValue>{status}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {COLUMNS.map((column) => (
                  <SelectItem key={column.status} value={column.status}>
                    {column.label}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </div>
        </div>
        <DialogFooter>
          <Button size="sm" variant="ghost-muted" onClick={onClose}>
            {gt("Cancel")}
          </Button>
          <Button
            size="sm"
            disabled={title.trim().length === 0}
            onClick={() =>
              onCreate({
                title: title.trim(),
                description: description.trim(),
                priority,
                phase,
                assignedAgent: agent.trim(),
                status,
              })
            }
          >
            {gt("Create task")}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

export function ProjectTasksPage() {
  const projects = useProjects();
  const [projectId, setProjectId] = useState(projects[0]?.id ?? "");
  const project = (projects.find((candidate) => candidate.id === projectId) ??
    projects[0] ??
    null) as Project | null;
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [createOpen, setCreateOpen] = useState(false);

  if (project === null) {
    return (
      <SidebarInset className="h-dvh min-h-0 overflow-hidden">
        <WorkspacePageHeader electron={isElectron}>
          <h1 className="text-sm font-semibold">
            <T>Tasks</T>
          </h1>
        </WorkspacePageHeader>
        <div className="grid flex-1 place-items-center p-8 text-center">
          <p className="text-sm text-muted-foreground">
            <T>Add a project to start assigning tasks.</T>
          </p>
        </div>
      </SidebarInset>
    );
  }

  return (
    <ProjectTasksContent
      key={project.id}
      project={project}
      projects={projects as ReadonlyArray<Project>}
      onProjectChange={setProjectId}
      selectedId={selectedId}
      onSelect={setSelectedId}
      createOpen={createOpen}
      onCreateOpenChange={setCreateOpen}
    />
  );
}

function ProjectTasksContent({
  project,
  projects,
  onProjectChange,
  selectedId,
  onSelect,
  createOpen,
  onCreateOpenChange,
}: {
  project: Project;
  projects: ReadonlyArray<Project>;
  onProjectChange: (id: string) => void;
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  createOpen: boolean;
  onCreateOpenChange: (open: boolean) => void;
}) {
  const gt = useGT();
  const tasksQuery = useAtomValue(
    serverEnvironment.tasksLive({
      environmentId: project.environmentId as never,
      input: { projectId: project.id as never },
    }) as never,
  ) as { data?: { tasks: ReadonlyArray<Task> } };
  const tasks = tasksQuery.data?.tasks ?? [];
  const selected = tasks.find((task) => task.id === selectedId) ?? null;
  const createTask = useAtomCommand(serverEnvironment.createTask, { reportFailure: false });
  const setTaskStatus = useAtomCommand(serverEnvironment.setTaskStatus, {
    reportFailure: false,
  });
  const updateTask = useAtomCommand(serverEnvironment.updateTask, { reportFailure: false });
  const deleteTask = useAtomCommand(serverEnvironment.deleteTask, { reportFailure: false });

  const create = async (input: {
    title: string;
    description: string;
    priority: TaskPriority;
    phase: TaskPhase;
    assignedAgent: string;
    status: TaskStatus;
  }) => {
    const result = await createTask({
      environmentId: project.environmentId as never,
      input: {
        projectId: project.id as never,
        title: input.title,
        ...(input.description.length === 0 ? {} : { description: input.description }),
        priority: input.priority,
        phase: input.phase,
        status: input.status,
        ...(input.assignedAgent.length === 0 ? {} : { assignedAgent: input.assignedAgent }),
      },
    });
    if (result._tag === "Success") {
      onSelect(result.value.task.id);
      onCreateOpenChange(false);
    }
  };

  const setStatus = async (status: TaskStatus) => {
    if (selected === null) return;
    await setTaskStatus({
      environmentId: project.environmentId as never,
      input: { id: selected.id, status },
    });
  };

  const assign = async (assignedAgent: string) => {
    if (selected === null) return;
    await updateTask({
      environmentId: project.environmentId as never,
      input: { id: selected.id, assignedAgent: assignedAgent.trim() || null },
    });
  };

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden">
      <div className="flex min-h-0 flex-1">
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <WorkspacePageHeader electron={isElectron} className="border-b bg-background">
            <div className="flex min-w-0 flex-1 items-center gap-2">
              <h1 className="text-sm font-semibold">
                <T>Tasks</T>
              </h1>
              <TaskViewTabs />
              <span className="text-xs text-muted-foreground">
                {tasks.length} {gt("tasks")}
              </span>
            </div>
            <div className="flex items-center gap-2">
              <Select value={project.id} onValueChange={(value) => value && onProjectChange(value)}>
                <SelectTrigger size="sm" className="max-w-48">
                  <SelectValue>{project.title}</SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  {projects.map((candidate) => (
                    <SelectItem key={candidate.id} value={candidate.id}>
                      {candidate.title}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
              <Button size="sm" onClick={() => onCreateOpenChange(true)}>
                <PlusIcon className="size-3.5" />
                {gt("Create task")}
              </Button>
            </div>
          </WorkspacePageHeader>

          <div className="min-h-0 flex-1 overflow-x-auto overflow-y-hidden bg-muted/20">
            <div className="flex h-full min-w-max gap-3 p-4">
              {COLUMNS.map((column) => {
                const columnTasks = tasks.filter((task) => task.status === column.status);
                return (
                  <section key={column.status} className="flex h-full w-72 flex-col">
                    <header className="mb-2 flex items-center gap-1.5 px-1">
                      <column.icon className="size-3.5" style={{ color: column.tone }} />
                      <h2 className="text-xs font-medium">{column.label}</h2>
                      <span className="ml-auto text-3xs text-muted-foreground">
                        {columnTasks.length}
                      </span>
                    </header>
                    <div className="min-h-0 flex-1 space-y-2 overflow-y-auto pr-1">
                      {columnTasks.length === 0 ? (
                        <p className="rounded-lg border border-dashed border-border p-3 text-center text-3xs text-muted-foreground">
                          <T>No tasks</T>
                        </p>
                      ) : (
                        columnTasks.map((task) => (
                          <TaskCard
                            key={task.id}
                            task={task}
                            selected={task.id === selectedId}
                            onClick={() => onSelect(task.id)}
                          />
                        ))
                      )}
                    </div>
                  </section>
                );
              })}
            </div>
          </div>
        </div>

        <aside className="flex w-80 shrink-0 flex-col border-l bg-background">
          {selected === null ? (
            <div className="grid flex-1 place-items-center p-6 text-center">
              <p className="text-xs text-muted-foreground">
                <T>Select a task to edit it.</T>
              </p>
            </div>
          ) : (
            <div className="min-h-0 flex-1 overflow-y-auto p-3">
              <div className="flex items-start justify-between gap-2">
                <h2 className="min-w-0 text-sm font-semibold">{selected.title}</h2>
                <Button
                  size="icon"
                  variant="ghost-muted"
                  aria-label={gt("Delete task")}
                  onClick={() =>
                    void deleteTask({
                      environmentId: project.environmentId as never,
                      input: { id: selected.id },
                    }).then(() => onSelect(null))
                  }
                >
                  <Trash2Icon className="size-3.5" />
                </Button>
              </div>
              <p className="mt-1 text-3xs text-muted-foreground">
                {selected.status.replace("_", " ")} · {selected.priority} ·{" "}
                {selected.phase.replace("_", " ")}
              </p>
              <div className="mt-3 grid grid-cols-2 gap-1">
                {COLUMNS.map((column) => (
                  <Button
                    key={column.status}
                    size="xs"
                    variant={selected.status === column.status ? "secondary" : "outline"}
                    onClick={() => void setStatus(column.status)}
                  >
                    {column.label}
                  </Button>
                ))}
              </div>
              <label className="mt-4 grid gap-1">
                <span className="text-3xs uppercase tracking-wider text-muted-foreground">
                  <T>Assigned agent</T>
                </span>
                <Input
                  size="sm"
                  value={selected.assignedAgent ?? ""}
                  onValueChange={(value) => void assign(value)}
                />
              </label>
              <div className="mt-4">
                <p className="text-3xs uppercase tracking-wider text-muted-foreground">
                  <T>Description</T>
                </p>
                <p className="mt-1 whitespace-pre-wrap text-xs text-foreground/80">
                  {selected.description || gt("No description.")}
                </p>
              </div>
              {selected.updates.length > 0 ? (
                <div className="mt-4">
                  <p className="text-3xs uppercase tracking-wider text-muted-foreground">
                    <T>Updates</T>
                  </p>
                  <div className="mt-1 space-y-1.5">
                    {selected.updates
                      .slice(-6)
                      .reverse()
                      .map((update) => (
                        <div
                          key={update.id}
                          className="rounded-md border border-border/70 bg-muted/40 px-2 py-1.5 text-3xs"
                        >
                          <p className="text-foreground/80">{update.message}</p>
                          <p className="text-muted-foreground">
                            {update.kind} · {new Date(update.at).toLocaleString()}
                          </p>
                        </div>
                      ))}
                  </div>
                </div>
              ) : null}
            </div>
          )}
        </aside>
      </div>

      {createOpen ? (
        <CreateTaskDialog
          onClose={() => onCreateOpenChange(false)}
          onCreate={(input) => void create(input)}
        />
      ) : null}
    </SidebarInset>
  );
}
