import { msg, T, useGT, useMessages } from "gt-react";
import { ListChecksIcon, SendIcon } from "lucide-react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent, WorkspaceTask } from "./types";

const STATUS_LABEL = {
  queued: msg("Waiting"),
  running: msg("In progress"),
  completed: msg("Done"),
  failed: msg("Failed"),
} as const;

const STATUS_TONE: Readonly<Record<WorkspaceTask["status"], string>> = {
  queued: "bg-muted text-muted-foreground",
  running: "bg-success/15 text-success-foreground",
  completed: "bg-primary/10 text-primary",
  failed: "bg-destructive/10 text-destructive-foreground",
};

/**
 * A team's tasks: the work its deputy handed to each member, one section per member. The
 * project's to-do list holds the big shared work; these are the concrete pieces per agent.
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
              : gt("When @{name} hands work to a member, it shows up here, per member.", {
                  name: deputyName,
                })}
          </p>
        </div>
      </div>
    );
  }
  const owners = members.filter((member) => assigned.some((task) => task.agentId === member.id));
  return (
    <div
      className={cn(
        "min-h-0 flex-1 space-y-3 overflow-y-auto p-3",
        readOnly && "pointer-events-none opacity-60",
      )}
    >
      {owners.map((member) => {
        const own = assigned.filter((task) => task.agentId === member.id);
        return (
          <section key={member.id} className="rounded-xl border border-border bg-card/40 p-2">
            <header className="mb-1.5 flex items-center gap-2 px-1">
              <AgentAvatar
                name={member.name}
                color={member.color}
                avatar={member.avatar}
                size="sm"
              />
              <span className="truncate text-xs font-medium">{member.name}</span>
              <span className="truncate text-4xs text-muted-foreground">{member.role}</span>
              <span className="ms-auto text-4xs text-muted-foreground">
                {gt("{done}/{count} done", {
                  done: own.filter((task) => task.status === "completed").length,
                  count: own.length,
                })}
              </span>
            </header>
            <ul className="space-y-1">
              {own.map((task) => (
                <li
                  key={task.id}
                  className="flex items-start gap-2 rounded-lg border border-border bg-background px-2 py-1.5"
                >
                  <span className="min-w-0 flex-1 text-xs leading-relaxed">{task.title}</span>
                  <span
                    className={cn(
                      "shrink-0 rounded-full px-1.5 py-0.5 text-4xs font-medium",
                      STATUS_TONE[task.status],
                    )}
                  >
                    {messages(STATUS_LABEL[task.status])}
                  </span>
                  {task.status === "queued" && !readOnly ? (
                    <Button
                      aria-label={gt("Send this task to {name}", { name: member.name })}
                      size="icon-xs"
                      variant="ghost"
                      onClick={() => onSendTask(task)}
                    >
                      <SendIcon className="size-3" />
                    </Button>
                  ) : null}
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </div>
  );
}
