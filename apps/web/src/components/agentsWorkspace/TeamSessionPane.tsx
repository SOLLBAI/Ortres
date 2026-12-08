import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import { threadKey } from "@t3tools/client-runtime/state/entities";
import { shouldShowLoadEarlierControl } from "@t3tools/client-runtime/state/threads";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { formatModelSlugName } from "@t3tools/shared/model";
import { T, useGT } from "gt-react";
import { ArrowLeftIcon, EyeIcon, MessagesSquareIcon, SquareIcon } from "lucide-react";
import { useState } from "react";

import { useThreadHistory, useThreadProjection } from "~/state/entities";
import { threadEnvironment } from "~/state/threads";
import { useAtomCommand } from "~/state/use-atom-command";
import type { MessagesTimelineHistoryControls } from "../chat/MessagesTimeline";
import { ReadOnlyThreadTimeline } from "../chat/ReadOnlyThreadTimeline";
import { Button } from "../ui/button";
import type { AgentModelChange } from "./agentModelLock";
import { modelOptionTriggerLabel } from "./agentModelLabels";
import type { AgentModelOption } from "./agentForm";
import { MemberRequests } from "./MemberRequests";
import { ModelPicker } from "./ModelPicker";
import type { AgentStatus } from "./types";
import { AgentAvatar, StatusPill } from "./WorkspaceChrome";

/**
 * The picker's friendly label for a stored slug. The catalog carries the model's real name
 * (`Tokenrouter1/…`); an agent may outlive its catalog entry, so an unknown slug falls back to
 * the chat page's formatted name instead of rendering the raw stored value.
 */
function sessionModelLabel(models: ReadonlyArray<AgentModelOption | string>, slug: string): string {
  const model = models.find((candidate) =>
    typeof candidate === "string" ? candidate === slug : candidate.slug === slug,
  );
  return model === undefined || typeof model === "string"
    ? formatModelSlugName(slug)
    : modelOptionTriggerLabel(model);
}

const NO_ATTACHMENT_URLS: ReadonlyMap<string, string> = new Map();
const noAttachmentUrls = () => NO_ATTACHMENT_URLS;
const ignore = () => {};

/**
 * A team member's session in the page's main pane, drawn like a chat with an agent but
 * read-only; the one thing that can change here is the member's model, and only while idle.
 */
export function TeamSessionPane({
  agent,
  environmentId,
  cwd,
  onBack,
  running,
  models,
  modelLocked,
  onModelChange,
}: {
  agent: {
    readonly name: string;
    readonly role: string;
    readonly color: string;
    readonly avatar?: string | undefined;
    readonly threadId: string;
    readonly status: AgentStatus;
    readonly providerLabel: string;
    readonly model: string;
  };
  environmentId: string;
  cwd: string | undefined;
  /** True while the session is being opened. */
  opening?: boolean | undefined;
  onBack: () => void;
  /** Set while the member is working; `stopping` once Stop was pressed. */
  running?: { readonly stopping: boolean; readonly onStop: () => void } | undefined;
  /** The models of the member's current provider; the provider itself is read-only here. */
  models: ReadonlyArray<AgentModelOption | string>;
  /** Set while the member works or has a queued/running task, so its model cannot change. */
  modelLocked: boolean;
  onModelChange: (model: string) => AgentModelChange;
}) {
  const gt = useGT();
  const [refused, setRefused] = useState(false);
  const ref = scopeThreadRef(environmentId as EnvironmentId, agent.threadId as ThreadId);
  const thread = useThreadProjection(ref);
  // Only the latest part of the session loads at first; earlier turns load on demand.
  const history = useThreadHistory(ref);
  const loadEarlier = useAtomCommand(threadEnvironment.loadEarlierHistory, {
    label: "load earlier thread history",
    reportFailure: false,
  });
  const historyControls: MessagesTimelineHistoryControls | undefined = shouldShowLoadEarlierControl(
    history,
  )
    ? {
        hasMoreHistory: history.hasMoreHistory,
        loading: history.loading,
        error: history.error,
        onLoadEarlier: (throughEntryId) => {
          void loadEarlier({
            environmentId: ref.environmentId,
            input: {
              threadId: ref.threadId,
              ...(throughEntryId === undefined ? {} : { throughEntryId }),
            },
          });
        },
      }
    : undefined;
  const changeModel = (model: string) => {
    if (modelLocked) return;
    setRefused(!onModelChange(model).changed);
  };
  // Under the read-only bar, like a composer's toolbar: the session's state and its model.
  const modelBar = (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      <StatusPill status={agent.status} />
      {agent.providerLabel === "" ? null : (
        <span className="max-w-32 truncate text-4xs text-muted-foreground">
          {agent.providerLabel}
        </span>
      )}
      {modelLocked || refused ? (
        <span className="min-w-0 flex-1 truncate text-4xs text-muted-foreground">
          <T>Model can only be changed while this agent is idle.</T>
        </span>
      ) : null}
      <div className="ms-auto flex min-w-0 items-center gap-2">
        <span className="text-4xs font-medium uppercase tracking-widest text-muted-foreground">
          <T>Model</T>
        </span>
        <div className="w-56 max-w-full">
          <ModelPicker
            models={models}
            value={agent.model}
            disabled={modelLocked}
            formatLabel={(slug) => sessionModelLabel(models, slug)}
            onChange={changeModel}
            ariaLabel={gt("Model")}
          />
        </div>
      </div>
    </div>
  );
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border px-2">
        <Button
          aria-label={gt("Back to team chat")}
          size="icon-xs"
          variant="ghost"
          onClick={onBack}
        >
          <ArrowLeftIcon className="size-3.5" />
        </Button>
        <AgentAvatar name={agent.name} color={agent.color} avatar={agent.avatar} size="sm" />
        <span className="truncate text-xs font-medium">
          {gt("{name}'s session", { name: agent.name })}
        </span>
        <span className="truncate text-4xs text-muted-foreground">{agent.role}</span>
        <span className="ms-auto inline-flex items-center gap-1 rounded-full bg-muted px-2 py-0.5 text-4xs text-muted-foreground">
          <EyeIcon className="size-3" />
          <T>Read-only</T>
        </span>
      </div>
      {thread === null ? (
        <>
          <p className="flex-1 py-6 text-center text-xs text-muted-foreground">
            <T>Loading the session…</T>
          </p>
          <div className="shrink-0 border-t border-border px-3 py-2">{modelBar}</div>
        </>
      ) : (
        // `data-chat-canvas` gives the timeline the gutters it has in a thread's own chat.
        <div
          data-chat-canvas
          className="flex min-h-0 flex-1 flex-col [--chat-lane-inset-end:0px] [--chat-lane-inset-start:0px] [--chat-timeline-gutter:0px]"
        >
          <ReadOnlyThreadTimeline
            threadKey={threadKey(ref)}
            environmentId={environmentId as EnvironmentId}
            markdownCwd={cwd}
            projection={thread.projection}
            historyControls={historyControls}
            attachmentUrls={noAttachmentUrls}
            onImageExpand={ignore}
            onFileOpen={ignore}
            renderHtmlRender={() => null}
          >
            {() => (
              // Where the composer would be: this session is watched here, not chatted with.
              <div className="chat-composer-lane shrink-0 pb-3">
                <MemberRequests
                  className="chat-content-lane mb-2"
                  environmentId={environmentId}
                  threadId={agent.threadId}
                  agentName={agent.name}
                />
                <div className="chat-content-lane flex flex-col gap-2 rounded-xl border border-dashed border-border bg-muted/40 px-3 py-2 text-3xs text-muted-foreground">
                  <div className="flex items-center gap-2">
                    <EyeIcon className="size-3.5 shrink-0" />
                    <span className="min-w-0 flex-1">
                      {gt("Read-only. Message @{name} from the team chat.", { name: agent.name })}
                    </span>
                    {running === undefined ? null : (
                      <Button
                        size="xs"
                        variant="destructive"
                        disabled={running.stopping}
                        aria-label={gt("Stop {name}", { name: agent.name })}
                        onClick={running.onStop}
                      >
                        <SquareIcon className="size-3 fill-current" />
                        {running.stopping ? <T>Stopping…</T> : <T>Stop</T>}
                      </Button>
                    )}
                    <Button size="xs" variant="outline" onClick={onBack}>
                      <MessagesSquareIcon className="size-3.5" />
                      <T>Team chat</T>
                    </Button>
                  </div>
                  {modelBar}
                </div>
              </div>
            )}
          </ReadOnlyThreadTimeline>
        </div>
      )}
    </div>
  );
}
