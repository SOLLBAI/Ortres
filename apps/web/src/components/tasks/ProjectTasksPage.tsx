/* oxlint-disable shadcn/no-arbitrary-values -- Task columns use status tone colors for priority and progress, and the board uses its own compact density. */
import { thrownErrorMessage } from "@ortres/client-runtime/errors";
import {
  type AtomCommandResult,
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import type { Task, TaskPhase, TaskPriority, TaskStatus, TaskUpdateKind } from "@ortres/contracts";
import { useAtomValue } from "@effect/atom-react";
import {
  ChevronRightIcon,
  CircleCheckIcon,
  CircleDashedIcon,
  CircleDotIcon,
  CirclePauseIcon,
  CircleXIcon,
  CornerDownRightIcon,
  PlusIcon,
  Trash2Icon,
} from "lucide-react";
import { msg, T, useGT, useLocale, useMessages } from "gt-react";
import { useState } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { isElectron } from "~/env";
import { m } from "~/i18n/messages";
import { useProjects } from "~/state/entities";
import { useEnvironmentQuery } from "~/state/query";
import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { SidebarInset } from "../ui/sidebar";
import { Textarea } from "../ui/textarea";
import { toastManager } from "../ui/toast";
import { WorkspacePageHeader } from "../WorkspacePageHeader";
import { AgentAssigneePicker } from "./AgentAssigneePicker";
import {
  canReopenTask,
  isClosedTaskStatus,
  OPEN_TASK_STATUSES,
  taskBoardCounts,
  taskDetailPatch,
  type TaskEditValues,
  taskStatusChange,
  USER_SETTABLE_TASK_STATUSES,
} from "./ProjectTasksPage.logic";
import { type AssignableAgent, useProjectAssignableAgents } from "./useProjectAssignableAgents";

const STATUS_DISPLAY = {
  todo: { label: msg("To do"), tone: "#7c9cff", icon: CircleDotIcon },
  in_progress: { label: msg("In progress"), tone: "#40c4ff", icon: CircleDotIcon },
  in_review: { label: msg("In review"), tone: "#b085ff", icon: CircleDotIcon },
  blocked: { label: msg("Blocked"), tone: "#ff6b7a", icon: CirclePauseIcon },
  done: { label: msg("Done"), tone: "#4cc38a", icon: CircleCheckIcon },
  cancelled: { label: msg("Cancelled"), tone: "#6b7590", icon: CircleDashedIcon },
  failed: { label: msg("Failed"), tone: "#ff5c5c", icon: CircleXIcon },
} satisfies Record<TaskStatus, { label: string; tone: string; icon: typeof CircleDotIcon }>;

const COLUMNS = OPEN_TASK_STATUSES.map((status) => ({ status, ...STATUS_DISPLAY[status] }));

/** Toasts a failed command; true when it succeeded. */
function commandSucceeded<A, E>(
  result: AtomCommandResult<A, E>,
  title: string,
): result is Extract<AtomCommandResult<A, E>, { readonly _tag: "Success" }> {
  if (result._tag === "Success") return true;
  if (!isAtomCommandInterrupted(result)) {
    toastManager.add({
      type: "error",
      title,
      description:
        thrownErrorMessage(squashAtomCommandFailure(result), m) ?? m(msg("An error occurred.")),
    });
  }
  return false;
}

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

const PHASE_LABELS: Readonly<Record<TaskPhase, string>> = {
  planning: msg("Planning"),
  implementation: msg("Implementation"),
  testing: msg("Testing"),
  review: msg("Review"),
  completion: msg("Completion"),
  unscheduled: msg("Unscheduled"),
};

const UPDATE_KIND_LABELS: Readonly<Record<TaskUpdateKind, string>> = {
  created: msg("Created"),
  status: msg("Status"),
  assignment: msg("Assignment"),
  progress: msg("Progress"),
  note: msg("Note"),
  artifact: msg("Artifact"),
  blocker: msg("Blocker"),
};

const priorityLabelOf = (priority: TaskPriority): string =>
  PRIORITIES.find((entry) => entry.value === priority)?.label ?? msg("Medium");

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
  draggable,
  onClick,
  onDragStart,
}: {
  task: Task;
  selected: boolean;
  draggable: boolean;
  onClick: () => void;
  onDragStart?: (event: React.DragEvent) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  return (
    <button
      type="button"
      draggable={draggable}
      onDragStart={onDragStart}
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
        <span>{messages(PHASE_LABELS[task.phase])}</span>
        {task.dependencies.length > 0 ? (
          <span>
            {gt("{count, plural, one {{count} dep} other {{count} deps}}", {
              count: task.dependencies.length,
            })}
          </span>
        ) : null}
        <span className="ml-auto">{task.progress ?? 0}%</span>
      </div>
      <div className="mt-1 h-1 overflow-hidden rounded-full bg-muted">
        <div
          className="h-full rounded-full bg-[#5b8cff]"
          style={{ width: `${task.progress ?? 0}%` }}
        />
      </div>
      {task.rollup ? (
        <div className="mt-2 flex flex-wrap items-center gap-1.5 text-3xs">
          <span className="rounded-full bg-muted px-1.5 py-0.5 text-muted-foreground">
            {task.rollup.partsDone}/{task.rollup.partsTotal} <T>parts</T>
          </span>
          {task.rollup.needsDecision ? (
            <span className="rounded-full bg-[#ff8a65]/15 px-1.5 py-0.5 text-[#ff8a65]">
              <T>Needs your decision</T>
            </span>
          ) : null}
          {task.rollup.awaitingConfirmation ? (
            <span className="rounded-full bg-[#5b8cff]/15 px-1.5 py-0.5 text-[#7c9cff]">
              <T>Waiting for confirmation</T>
            </span>
          ) : null}
        </div>
      ) : null}
    </button>
  );
}

function CreateTaskDialog({
  agents,
  busy,
  onClose,
  onCreate,
}: {
  agents: ReadonlyArray<AssignableAgent>;
  busy: boolean;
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
  const messages = useMessages();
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
            <T>Add work to the project task list and assign it to one of its agents.</T>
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
                <SelectValue>{messages(priorityLabelOf(priority))}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {PRIORITIES.map((entry) => (
                  <SelectItem key={entry.value} value={entry.value}>
                    {messages(entry.label)}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
            <Select value={phase} onValueChange={(value) => value && setPhase(value as TaskPhase)}>
              <SelectTrigger>
                <SelectValue>{messages(PHASE_LABELS[phase])}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {PHASES.map((entry) => (
                  <SelectItem key={entry} value={entry}>
                    {messages(PHASE_LABELS[entry])}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
            <AgentAssigneePicker
              agents={agents}
              value={agent}
              onChange={setAgent}
              ariaLabel={gt("Assigned agent")}
            />
            <Select
              value={status}
              onValueChange={(value) => value && setStatus(value as TaskStatus)}
            >
              <SelectTrigger>
                <SelectValue>{messages(STATUS_DISPLAY[status].label)}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {COLUMNS.map((column) => (
                  <SelectItem key={column.status} value={column.status}>
                    {messages(column.label)}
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
            disabled={busy || title.trim().length === 0}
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

function EditTaskDialog({
  task,
  agents,
  busy,
  canOperate,
  onClose,
  onSave,
  onConfirm,
  onDelete,
}: {
  task: Task;
  agents: ReadonlyArray<AssignableAgent>;
  busy: boolean;
  canOperate: boolean;
  onClose: () => void;
  onSave: (
    patch: Partial<TaskEditValues>,
    statusChange: ReturnType<typeof taskStatusChange>,
  ) => void;
  onConfirm: () => void;
  onDelete: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const locale = useLocale();
  const [initial] = useState(() => ({
    title: task.title.trim(),
    description: task.description.trim(),
    priority: task.priority,
    phase: task.phase,
    assignedAgent: task.assignedAgent ?? null,
    status: task.status,
  }));
  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description);
  const [priority, setPriority] = useState<TaskPriority>(task.priority);
  const [phase, setPhase] = useState<TaskPhase>(task.phase);
  const [agent, setAgent] = useState(task.assignedAgent ?? "");
  const [status, setStatus] = useState<TaskStatus>(task.status);
  const [blockedReason, setBlockedReason] = useState(task.blockedReason ?? "");

  const trimmedTitle = title.trim();
  const statusChanged = status !== initial.status;
  const needsReason = statusChanged && status === "blocked" && blockedReason.trim().length === 0;
  const canSave = canOperate && !busy && trimmedTitle.length > 0 && !needsReason;

  const save = () => {
    if (!canSave) return;
    onSave(
      taskDetailPatch(initial, {
        title: trimmedTitle,
        description: description.trim(),
        priority,
        phase,
        assignedAgent: agent.trim().length === 0 ? null : agent.trim(),
      }),
      taskStatusChange(initial.status, status, blockedReason),
    );
  };

  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogPopup className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>
            <T>Edit task</T>
          </DialogTitle>
          <DialogDescription>
            <T>Update the details, assignment, and status of this task.</T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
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
            className="min-h-24"
          />
          <div className="grid grid-cols-2 gap-2">
            <Select
              value={priority}
              onValueChange={(value) => value && setPriority(value as TaskPriority)}
            >
              <SelectTrigger>
                <SelectValue>{messages(priorityLabelOf(priority))}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {PRIORITIES.map((entry) => (
                  <SelectItem key={entry.value} value={entry.value}>
                    {messages(entry.label)}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
            <Select value={phase} onValueChange={(value) => value && setPhase(value as TaskPhase)}>
              <SelectTrigger>
                <SelectValue>{messages(PHASE_LABELS[phase])}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {PHASES.map((entry) => (
                  <SelectItem key={entry} value={entry}>
                    {messages(PHASE_LABELS[entry])}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </div>
          <AgentAssigneePicker
            agents={agents}
            value={agent}
            onChange={setAgent}
            ariaLabel={gt("Assigned agent")}
          />
          <div>
            <p className="text-3xs uppercase tracking-wider text-muted-foreground">
              <T>Status</T>
            </p>
            <div className="mt-1.5 grid grid-cols-2 gap-1.5 sm:grid-cols-4">
              {USER_SETTABLE_TASK_STATUSES.map((entry) => {
                const display = STATUS_DISPLAY[entry];
                // Done is refused server-side while parts are unfinished or the
                // task waits for confirmation; disable it here when the rollup
                // already says so, instead of letting the save fail.
                const doneBlocked =
                  entry === "done" &&
                  task.rollup !== undefined &&
                  (task.rollup.awaitingConfirmation ||
                    (task.rollup.partsTotal > 0 &&
                      task.rollup.partsDone + task.rollup.partsCancelled < task.rollup.partsTotal));
                return (
                  <Button
                    key={entry}
                    size="xs"
                    variant={entry === status ? "secondary" : "outline"}
                    disabled={!canOperate || doneBlocked}
                    onClick={() => setStatus(entry)}
                  >
                    <display.icon className="size-3.5" style={{ color: display.tone }} />
                    {messages(display.label)}
                  </Button>
                );
              })}
            </div>
            {status === "blocked" ? (
              <div className="mt-2">
                <Input
                  aria-label={gt("Blocker reason")}
                  placeholder={gt("Blocker reason")}
                  value={blockedReason}
                  onValueChange={setBlockedReason}
                />
                {needsReason ? (
                  <p className="mt-1 text-3xs text-warning-foreground">
                    <T>A blocked task needs a reason.</T>
                  </p>
                ) : null}
              </div>
            ) : null}
          </div>
          {task.updates.length > 0 ? (
            <div>
              <p className="text-3xs uppercase tracking-wider text-muted-foreground">
                <T>Updates</T>
              </p>
              <div className="mt-1.5 space-y-1.5">
                {task.updates
                  .slice(-6)
                  .reverse()
                  .map((update) => (
                    <div
                      key={update.id}
                      className="rounded-md border border-border/70 bg-muted/40 px-2 py-1.5 text-3xs"
                    >
                      <p className="text-foreground/80">{update.message}</p>
                      <p className="text-muted-foreground">
                        {messages(UPDATE_KIND_LABELS[update.kind])} ·{" "}
                        {new Date(update.at).toLocaleString(locale)}
                      </p>
                    </div>
                  ))}
              </div>
            </div>
          ) : null}
        </DialogPanel>
        <DialogFooter className="sm:justify-between">
          <Button
            size="sm"
            variant="ghost-destructive"
            disabled={busy || !canOperate}
            onClick={onDelete}
          >
            <Trash2Icon className="size-3.5" />
            {gt("Delete task")}
          </Button>
          <div className="flex gap-2">
            {task.rollup?.awaitingConfirmation ? (
              <Button size="sm" disabled={busy || !canOperate} onClick={onConfirm}>
                {gt("Confirm and finish")}
              </Button>
            ) : null}
            <Button size="sm" variant="ghost-muted" onClick={onClose}>
              {gt("Cancel")}
            </Button>
            <Button size="sm" disabled={!canSave} onClick={save}>
              {gt("Save changes")}
            </Button>
          </div>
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
  const [editingId, setEditingId] = useState<string | null>(null);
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
      editingId={editingId}
      onEditingChange={setEditingId}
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
  editingId,
  onEditingChange,
  createOpen,
  onCreateOpenChange,
}: {
  project: Project;
  projects: ReadonlyArray<Project>;
  onProjectChange: (id: string) => void;
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  editingId: string | null;
  onEditingChange: (id: string | null) => void;
  createOpen: boolean;
  onCreateOpenChange: (open: boolean) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const agents = useProjectAssignableAgents(project);
  const tasksQuery = useEnvironmentQuery(
    serverEnvironment.tasksLive({
      environmentId: project.environmentId as never,
      input: { projectId: project.id as never },
    }),
  );
  // Every task mutation needs the same operate scope (clientRpcPermissions).
  const canOperate = useAtomValue(
    serverEnvironment.updateTask.permissionAtom(project.environmentId as never),
  );
  const [busy, setBusy] = useState(false);
  const tasks = tasksQuery.data?.tasks ?? [];
  const closedTasks = tasks.filter((task) => isClosedTaskStatus(task.status));
  const counts = taskBoardCounts(tasks, OPEN_TASK_STATUSES);
  const editing = tasks.find((task) => task.id === editingId) ?? null;
  const createTask = useAtomCommand(serverEnvironment.createTask, { reportFailure: false });
  const setTaskStatus = useAtomCommand(serverEnvironment.setTaskStatus, {
    reportFailure: false,
  });
  const confirmTask = useAtomCommand(serverEnvironment.confirmTask, { reportFailure: false });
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
    setBusy(true);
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
    setBusy(false);
    if (commandSucceeded(result, gt("Could not create task"))) {
      onSelect(result.value.task.id);
      onEditingChange(null);
      onCreateOpenChange(false);
    }
  };

  const saveEdit = async (
    patch: Partial<TaskEditValues>,
    statusChange: ReturnType<typeof taskStatusChange>,
  ) => {
    if (editing === null) return;
    const hasDetailChanges = Object.keys(patch).length > 0;
    if (!hasDetailChanges && statusChange === null) {
      onEditingChange(null);
      return;
    }
    setBusy(true);
    const updated = hasDetailChanges
      ? await updateTask({
          environmentId: project.environmentId as never,
          input: { id: editing.id, ...patch },
        })
      : null;
    if (updated !== null && updated._tag !== "Success") {
      setBusy(false);
      commandSucceeded(updated, gt("Could not save task"));
      return;
    }
    const result =
      statusChange !== null
        ? await setTaskStatus({
            environmentId: project.environmentId as never,
            input: { id: editing.id, ...statusChange },
          })
        : updated;
    setBusy(false);
    if (result !== null && commandSucceeded(result, gt("Could not save task"))) {
      onEditingChange(null);
    }
  };

  const reopen = async (id: Task["id"]) => {
    setBusy(true);
    const result = await setTaskStatus({
      environmentId: project.environmentId as never,
      input: { id, status: "todo" },
    });
    setBusy(false);
    commandSucceeded(result, gt("Could not change the task status"));
  };

  const removeTask = async () => {
    if (editing === null) return;
    const message = `${gt('Delete "{title}"?', { title: editing.title })}\n${gt("This cannot be undone.")}`;
    const confirmed = (await requestConfirmDialog(message, { variant: "destructive" })) ?? false;
    if (!confirmed) return;
    setBusy(true);
    const result = await deleteTask({
      environmentId: project.environmentId as never,
      input: { id: editing.id },
    });
    setBusy(false);
    if (commandSucceeded(result, gt("Could not delete task"))) {
      onSelect(null);
      onEditingChange(null);
    }
  };

  const confirmEditing = async () => {
    if (editing === null) return;
    setBusy(true);
    const result = await confirmTask({
      environmentId: project.environmentId as never,
      input: { id: editing.id },
    });
    setBusy(false);
    if (commandSucceeded(result, gt("Could not change the task status"))) onEditingChange(null);
  };

  // Drag-and-drop moves reuse the same set-status command as the dialog, so
  // every server guard (failed agent-only, parts rollup, confirmation) applies.
  // Blocked is not a drop target: it needs a reason, which only the dialog collects.
  const [draggedTaskId, setDraggedTaskId] = useState<Task["id"] | null>(null);
  const [dragOverStatus, setDragOverStatus] = useState<TaskStatus | null>(null);
  const dropOnStatus = async (target: TaskStatus) => {
    const id = draggedTaskId;
    setDraggedTaskId(null);
    setDragOverStatus(null);
    if (id === null || !canOperate || busy) return;
    const task = tasks.find((candidate) => candidate.id === id);
    if (task === undefined || taskStatusChange(task.status, target, "") === null) return;
    setBusy(true);
    const result = await setTaskStatus({
      environmentId: project.environmentId as never,
      input: { id, status: target },
    });
    setBusy(false);
    commandSucceeded(result, gt("Could not change the task status"));
  };
  const boardColumnProps = (target: TaskStatus) => ({
    onDragOver: (event: React.DragEvent) => {
      if (draggedTaskId === null || !canOperate) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = "move";
      setDragOverStatus(target);
    },
    onDragLeave: () => setDragOverStatus((current) => (current === target ? null : current)),
    onDrop: (event: React.DragEvent) => {
      event.preventDefault();
      void dropOnStatus(target);
    },
  });

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden">
      <div className="flex min-h-0 flex-1">
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <WorkspacePageHeader electron={isElectron} className="border-b bg-background">
            <div className="flex min-w-0 flex-1 items-center gap-2">
              <h1 className="text-sm font-semibold">
                <T>Tasks</T>
              </h1>
              {tasksQuery.data === null ? null : (
                <span className="text-xs text-muted-foreground">
                  {counts.closed === 0
                    ? gt("{count, plural, one {{count} task} other {{count} tasks}}", {
                        count: counts.shown,
                      })
                    : gt(
                        "{count, plural, one {{count} task} other {{count} tasks}} · {closed} closed",
                        { count: counts.shown, closed: counts.closed },
                      )}
                </span>
              )}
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
              <Button size="sm" disabled={!canOperate} onClick={() => onCreateOpenChange(true)}>
                <PlusIcon className="size-3.5" />
                {gt("Create task")}
              </Button>
            </div>
          </WorkspacePageHeader>

          {tasksQuery.data === null ? (
            <div className="grid flex-1 place-items-center p-8 text-center">
              {tasksQuery.error === null ? (
                <p className="text-sm text-muted-foreground">
                  <T>Loading tasks…</T>
                </p>
              ) : (
                <div className="space-y-1">
                  <p className="text-sm font-medium">
                    <T>Could not load tasks.</T>
                  </p>
                  <p className="text-xs text-muted-foreground">{tasksQuery.error}</p>
                </div>
              )}
            </div>
          ) : (
            <div className="min-h-0 flex-1 overflow-x-auto overflow-y-hidden bg-muted/20">
              <div className="flex h-full min-w-max gap-3 p-4">
                {COLUMNS.map((column) => {
                  const columnTasks = tasks.filter((task) => task.status === column.status);
                  const isDropTarget = dragOverStatus === column.status;
                  return (
                    <section
                      key={column.status}
                      data-task-column={column.status}
                      className={
                        isDropTarget
                          ? "flex h-full w-72 flex-col rounded-lg outline outline-2 outline-[#5b8cff]/70"
                          : "flex h-full w-72 flex-col"
                      }
                      {...(column.status === "blocked" ? {} : boardColumnProps(column.status))}
                    >
                      <header className="mb-2 flex items-center gap-1.5 px-1">
                        <column.icon className="size-3.5" style={{ color: column.tone }} />
                        <h2 className="text-xs font-medium">{messages(column.label)}</h2>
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
                              draggable={canOperate}
                              onDragStart={(event) => {
                                setDraggedTaskId(task.id);
                                event.dataTransfer.effectAllowed = "move";
                                event.dataTransfer.setData("text/plain", task.id);
                              }}
                              onClick={() => {
                                onSelect(task.id);
                                onEditingChange(task.id);
                              }}
                            />
                          ))
                        )}
                      </div>
                    </section>
                  );
                })}
                <Collapsible className="flex h-full w-72 flex-col" {...boardColumnProps("done")}>
                  <CollapsibleTrigger className="group mb-2 flex items-center gap-1.5 px-1 text-left">
                    <ChevronRightIcon className="size-3.5 text-muted-foreground transition-transform group-data-panel-open:rotate-90" />
                    <span className="text-xs font-medium">
                      <T>Closed</T>
                    </span>
                    <span className="ml-auto text-3xs text-muted-foreground">
                      {closedTasks.length}
                    </span>
                  </CollapsibleTrigger>
                  <CollapsiblePanel animate={false} className="min-h-0 flex-1 overflow-y-auto">
                    <div className="space-y-2 pr-1">
                      {closedTasks.length === 0 ? (
                        <p className="rounded-lg border border-dashed border-border p-3 text-center text-3xs text-muted-foreground">
                          <T>No tasks</T>
                        </p>
                      ) : (
                        closedTasks.map((task) => {
                          const display = STATUS_DISPLAY[task.status];
                          return (
                            <div key={task.id} className="space-y-1">
                              <TaskCard
                                task={task}
                                selected={task.id === selectedId}
                                draggable={canOperate}
                                onDragStart={(event) => {
                                  setDraggedTaskId(task.id);
                                  event.dataTransfer.effectAllowed = "move";
                                  event.dataTransfer.setData("text/plain", task.id);
                                }}
                                onClick={() => {
                                  onSelect(task.id);
                                  onEditingChange(task.id);
                                }}
                              />
                              <div className="flex items-center justify-between gap-1.5 px-1 text-3xs text-muted-foreground">
                                <span className="flex items-center gap-1">
                                  <display.icon
                                    className="size-3"
                                    style={{ color: display.tone }}
                                  />
                                  {messages(display.label)}
                                </span>
                                {canReopenTask(task.status) ? (
                                  <Button
                                    size="xs"
                                    variant="outline"
                                    disabled={busy || !canOperate}
                                    onClick={() => void reopen(task.id)}
                                  >
                                    {gt("Reopen", {
                                      $context: "verb, moves a closed task back to To do",
                                    })}
                                  </Button>
                                ) : null}
                              </div>
                            </div>
                          );
                        })
                      )}
                    </div>
                  </CollapsiblePanel>
                </Collapsible>
              </div>
            </div>
          )}
        </div>
      </div>

      {editing === null ? null : (
        <EditTaskDialog
          key={editing.id}
          task={editing}
          agents={agents}
          busy={busy}
          canOperate={canOperate}
          onClose={() => onEditingChange(null)}
          onSave={(input, statusChange) => void saveEdit(input, statusChange)}
          onConfirm={() => void confirmEditing()}
          onDelete={() => void removeTask()}
        />
      )}

      {createOpen ? (
        <CreateTaskDialog
          agents={agents}
          busy={busy}
          onClose={() => onCreateOpenChange(false)}
          onCreate={(input) => void create(input)}
        />
      ) : null}
    </SidebarInset>
  );
}
