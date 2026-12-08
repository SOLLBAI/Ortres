import { deriveThreadTitleSeed } from "@t3tools/client-runtime/operations";
import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import type { ThreadId } from "@t3tools/contracts";
import { useNavigate } from "@tanstack/react-router";
import { useGT } from "gt-react";
import { LayersIcon } from "lucide-react";
import { useState } from "react";

import { m } from "../i18n/messages";
import { newMessageId, newThreadId } from "../lib/utils";
import {
  closeParallelWorktreesDialog,
  type ParallelWorktreesRequest,
  useParallelWorktreesRequest,
  useParallelWorktreesSession,
} from "../parallelWorktreesStore";
import { threadEnvironment } from "../state/threads";
import { useOrchestrationCommand } from "../state/use-orchestration-command";
import { buildThreadRouteParams } from "../threadRoutes";
import { Alert, AlertDescription } from "./ui/alert";
import { Button } from "./ui/button";
import { Checkbox } from "./ui/checkbox";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "./ui/dialog";
import { Spinner } from "./ui/spinner";
import { Textarea } from "./ui/textarea";
import { stackedThreadToast, toastManager } from "./ui/toast";

const COORDINATOR_PROMPT = `Split this feature into independent tasks that can run in parallel.
For each task, call delegate_task with isolation: "worktree" so the worker gets its own checkout and branch, and keep tasks scoped to the fewest shared files possible.
Report each worker task id and branch once they are running.

Feature:
{brief}`;

/** One task per line; blank lines are ignored. */
function parseParallelTasks(text: string): ReadonlyArray<string> {
  const seen = new Set<string>();
  const tasks: string[] = [];
  for (const line of text.split("\n")) {
    const task = line.trim();
    if (task === "" || seen.has(task)) continue;
    seen.add(task);
    tasks.push(task);
  }
  return tasks;
}

export function ParallelWorktreesDialogHost() {
  const request = useParallelWorktreesRequest();
  const session = useParallelWorktreesSession();
  return request === null ? null : <ParallelWorktreesDialog key={session} request={request} />;
}

function ParallelWorktreesDialog({ request }: { readonly request: ParallelWorktreesRequest }) {
  const gt = useGT();
  const navigate = useNavigate();
  const startThreadTurn = useOrchestrationCommand(threadEnvironment.startTurn, {
    reportFailure: false,
  });
  const [text, setText] = useState("");
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [agentSplits, setAgentSplits] = useState(false);
  const brief = text.trim();
  const tasks = parseParallelTasks(text);

  const start = async () => {
    if (brief === "" || starting) return;
    setStarting(true);
    setError(null);
    // oxlint-disable-next-line react/purity -- runs in an event handler (oxc#27309)
    const createdAt = new Date().toISOString();
    const started: ThreadId[] = [];
    const prompts = agentSplits ? [COORDINATOR_PROMPT.replace("{brief}", () => brief)] : tasks;
    let failed = 0;
    for (const prompt of prompts) {
      const threadId = newThreadId();
      const title = agentSplits
        ? gt("Parallel: {project}", { project: request.projectTitle })
        : deriveThreadTitleSeed({ text: prompt, attachments: [] }, m);
      try {
        const result = await startThreadTurn({
          environmentId: request.environmentId,
          input: {
            threadId,
            message: {
              messageId: newMessageId(),
              role: "user",
              attachments: [],
              text: prompt,
            },
            modelSelection: request.modelSelection,
            titleSeed: title,
            runtimeMode: request.runtimeMode,
            interactionMode: request.interactionMode,
            bootstrap: {
              createThread: {
                projectId: request.projectId,
                title,
                modelSelection: request.modelSelection,
                runtimeMode: request.runtimeMode,
                interactionMode: request.interactionMode,
                branch: request.baseBranch,
                worktreePath: null,
                createdAt,
              },
              ...(agentSplits
                ? {}
                : {
                    prepareWorktree: {
                      projectCwd: request.workspaceRoot,
                      baseBranch: request.baseBranch,
                      requireWorktree: true,
                    },
                    runSetupScript: true,
                  }),
            },
            createdAt,
          },
        });
        if (result._tag === "Success") started.push(threadId);
        else failed += 1;
      } catch {
        failed += 1;
      }
    }
    setStarting(false);
    if (started.length > 0) {
      toastManager.add(
        stackedThreadToast({
          type: failed > 0 ? "warning" : "success",
          title:
            failed > 0
              ? gt("Started {started} of {total} worktree sessions", {
                  started: started.length,
                  total: prompts.length,
                })
              : gt("Started {count} worktree sessions", { count: started.length }),
        }),
      );
      const first = started[0]!;
      closeParallelWorktreesDialog();
      void navigate({
        to: "/$environmentId/$threadId",
        params: buildThreadRouteParams(scopeThreadRef(request.environmentId, first)),
      });
      return;
    }
    setError(
      failed > 0 ? gt("Could not start any worktree session.") : gt("Add at least one task."),
    );
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !starting) closeParallelWorktreesDialog();
      }}
    >
      <DialogPopup className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>
            <span className="inline-flex items-center gap-2">
              <LayersIcon className="size-4" />
              {gt("Parallel worktrees")}
            </span>
          </DialogTitle>
          <DialogDescription>
            {gt(
              "Each task starts its own thread in a new worktree of {project}, so agents edit separate checkouts and commit on separate branches.",
              { project: request.projectTitle },
            )}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="space-y-3">
            <Textarea
              aria-label={gt("Tasks, one per line")}
              placeholder={gt(
                "Add keyboard shortcuts\nFix the flaky login test\nRewrite the settings copy",
              )}
              rows={8}
              value={text}
              disabled={starting}
              onChange={(event) => setText(event.currentTarget.value)}
            />
            <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground">
              <Checkbox
                checked={agentSplits}
                disabled={starting}
                onCheckedChange={(checked) => setAgentSplits(checked === true)}
              />
              {gt("Let an agent split this brief and start the workers")}
            </label>
            <p className="text-muted-foreground text-xs">
              {agentSplits
                ? gt("One coordinator starts workers, each in its own worktree.")
                : tasks.length === 1
                  ? gt("1 task starts 1 worktree on {branch}.", { branch: request.baseBranch })
                  : gt("{count} tasks start {count} worktrees on {branch}.", {
                      count: tasks.length,
                      branch: request.baseBranch,
                    })}
            </p>
            {error === null ? null : (
              <Alert variant="error">
                <AlertDescription>{error}</AlertDescription>
              </Alert>
            )}
          </div>
        </DialogPanel>
        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            disabled={starting}
            onClick={closeParallelWorktreesDialog}
          >
            {gt("Cancel")}
          </Button>
          <Button type="button" disabled={starting || brief === ""} onClick={() => void start()}>
            {starting ? <Spinner /> : null}
            {agentSplits
              ? gt("Start coordinator")
              : tasks.length === 1
                ? gt("Start worktree")
                : gt("Start {count} worktrees", { count: tasks.length })}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
