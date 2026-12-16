import { MemberAccessControl } from "./MemberAccessControl";
import type { ExecutionMode } from "./executionMode";
import { scopeThreadRef } from "@ortres/client-runtime/environment";
import { threadKey } from "@ortres/client-runtime/state/entities";
import { shouldShowLoadEarlierControl } from "@ortres/client-runtime/state/threads";
import type {
  EnvironmentId,
  ProviderInstanceId,
  ServerProvider,
  ThreadId,
} from "@ortres/contracts";
import { formatModelSlugName } from "@ortres/shared/model";
import { T, useGT } from "gt-react";
import {
  ArrowLeftIcon,
  ChevronDownIcon,
  EyeIcon,
  HistoryIcon,
  MessagesSquareIcon,
  RotateCcwIcon,
  SquareIcon,
} from "lucide-react";
import { useState } from "react";

import { useThreadHistory, useThreadProjection } from "~/state/entities";
import { threadEnvironment } from "~/state/threads";
import { useAtomCommand } from "~/state/use-atom-command";
import { deriveProviderInstanceEntries } from "~/providerInstances";
import type { MessagesTimelineHistoryControls } from "../chat/MessagesTimeline";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { ReadOnlyThreadTimeline } from "../chat/ReadOnlyThreadTimeline";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuItemDetail, MenuItemLabel, MenuPopup, MenuTrigger } from "../ui/menu";
import type { AgentModelChange } from "./agentModelLock";
import { modelOptionTriggerLabel } from "./agentModelLabels";
import type { AgentModelOption } from "./agentForm";
import { MemberRequests } from "./MemberRequests";
import { pastSessionsNewestFirst } from "./retiredSessions";
import type { AgentStatus, WorkspaceAgent, WorkspaceGroup, WorkspacePastSession } from "./types";
import { AgentAvatar, StatusPill } from "./WorkspaceChrome";
import { AgentEffortMenu } from "./AgentRunControls";
import { reasoningEffortDescriptor } from "./agentEffort";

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

const SESSION_TIME = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
});

/** A task's first line, cut short for the session picker. */
function shortTask(task: string): string {
  const line = task.trim().split("\n", 1)[0] ?? "";
  return line.length > 60 ? `${line.slice(0, 59)}…` : line;
}

function sessionEndedLabel(endedAt: string): string {
  const time = Date.parse(endedAt);
  return Number.isFinite(time) ? SESSION_TIME.format(time) : "";
}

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
  providers,
  modelLocked,
  onModelChange,
  onRetry,
  backup,
  access,
  effort,
}: {
  agent: {
    /** The provider instance it runs on, for the model chip's icon. */
    readonly providerInstanceId?: string | undefined;
    readonly name: string;
    readonly role: string;
    readonly color: string;
    readonly avatar?: string | undefined;
    readonly threadId: string;
    readonly status: AgentStatus;
    readonly providerLabel: string;
    readonly model: string;
    /** Sessions it left for new ones; each can be opened here, read-only. */
    readonly pastSessions?: ReadonlyArray<WorkspacePastSession>;
  };
  environmentId: string;
  cwd: string | undefined;
  /** True while the session is being opened. */
  opening?: boolean | undefined;
  onBack: () => void;
  /** Set while the member is working; `stopping` once Stop was pressed. */
  running?: { readonly stopping: boolean; readonly onStop: () => void } | undefined;
  /** Provider instances and their models, for the shared chat picker. */
  providers: ReadonlyArray<ServerProvider>;
  /** Set while the member works or has a queued/running task, so its model cannot change. */
  modelLocked: boolean;
  onModelChange: (model: string) => AgentModelChange;
  /** Runs the failed request again; shown beside the Failed badge when there is one. */
  onRetry?: (() => void) | undefined;
  /** The backup model it runs on now, and its own model to return to after this request. */
  backup?: { readonly model: string; readonly original: string } | undefined;
  /** The member's access level, changed here like in its settings; applies from its next turn. */
  access?:
    | {
        readonly agent: Pick<WorkspaceAgent, "executionMode" | "followsTeamAccess">;
        readonly group: Pick<WorkspaceGroup, "defaultExecutionMode"> | null;
        readonly disabled: boolean;
        readonly onChange: (patch: {
          executionMode: ExecutionMode;
          followsTeamAccess: boolean;
        }) => void;
      }
    | undefined;
  /** The member's thinking level, changed here like the model; applies from its next turn. */
  effort?:
    | {
        readonly value: string | undefined;
        readonly disabled: boolean;
        readonly onChange: (effort: string) => void;
      }
    | undefined;
}) {
  const gt = useGT();
  const [refused, setRefused] = useState(false);
  const pastSessions = pastSessionsNewestFirst(agent);
  /** An earlier session opened from the picker; null shows the current one. */
  const [shownPast, setShownPast] = useState<WorkspacePastSession | null>(null);
  const past =
    shownPast !== null && pastSessions.some((session) => session.threadId === shownPast.threadId)
      ? shownPast
      : null;
  const ref = scopeThreadRef(
    environmentId as EnvironmentId,
    (past?.threadId ?? agent.threadId) as ThreadId,
  );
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
  // The same picker as the chat composer; the member's provider stays read-only here.
  const instanceEntries = deriveProviderInstanceEntries(providers);
  const modelOptionsByInstance = new Map(
    instanceEntries.map((entry) => [entry.instanceId, entry.models]),
  );
  const activeInstanceId = (agent.providerInstanceId ??
    instanceEntries[0]?.instanceId ??
    "") as ProviderInstanceId;
  const activeEntry =
    instanceEntries.find((entry) => entry.instanceId === activeInstanceId) ?? null;
  // The model's own effort levels, beside its chip.
  const effortDescriptor = reasoningEffortDescriptor(
    providers,
    agent.providerInstanceId ?? "",
    agent.model,
  );
  const effortValue =
    effort?.value ||
    effortDescriptor?.currentValue ||
    effortDescriptor?.options.find((option) => option.isDefault)?.id ||
    "";
  const effortControl =
    effort === undefined ? null : effortDescriptor === null ? (
      <span className="shrink-0 whitespace-nowrap rounded-full border border-border/70 px-2 py-1 text-3xs text-muted-foreground">
        <T>No effort levels</T>
      </span>
    ) : (
      <AgentEffortMenu
        descriptor={effortDescriptor}
        value={effortValue}
        disabled={effort.disabled}
        onChange={effort.onChange}
      />
    );
  // Inside the read-only box: the member's status, and why the model cannot change now.
  const statusRow = (
    <div data-team-session-status-column className="flex min-w-0 flex-col items-start gap-1">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <StatusPill status={agent.status} />
        {agent.status !== "failed" || past !== null ? null : (
          <>
            {onRetry === undefined ? null : (
              <Button size="xs" variant="outline" onClick={onRetry}>
                <RotateCcwIcon className="size-3.5" />
                <T>Retry</T>
              </Button>
            )}
            {activeEntry === null ? null : (
              <ProviderModelPicker
                environmentId={environmentId as EnvironmentId}
                activeInstanceId={activeInstanceId}
                model={agent.model}
                lockedProvider={activeEntry.driverKind ?? null}
                instanceEntries={instanceEntries}
                modelOptionsByInstance={modelOptionsByInstance}
                size="sm"
                isComposerOwned
                disabled={modelLocked}
                triggerClassName="max-w-48 min-w-0"
                triggerLabel={gt("Change model")}
                triggerAriaLabel={gt("Change model")}
                onInstanceModelChange={(instanceId, model) => {
                  if (instanceId !== activeInstanceId) return;
                  changeModel(model);
                }}
              />
            )}
          </>
        )}
        {backup === undefined ? null : (
          <span
            aria-label={gt(
              "Switched to a backup model ({backup}) after a stop; returns to {original} when this request finishes.",
              { backup: backup.model, original: backup.original },
            )}
            className="max-w-56 truncate rounded bg-warning/15 px-1.5 py-0.5 text-4xs font-medium text-warning"
          >
            <T>Backup</T> · {backup.model}
          </span>
        )}
        {modelLocked || refused ? (
          <span className="min-w-0 truncate text-4xs text-muted-foreground">
            <T>Model can only be changed while this agent is idle.</T>
          </span>
        ) : null}
      </div>
    </div>
  );
  // Below the box, like the bar under the chat composer: access, model and thinking.
  const modelBar = (
    <div className="flex min-w-0 items-center justify-between gap-2 px-1 pt-1.5">
      <div data-team-session-access-column className="min-w-0">
        {access === undefined ? null : (
          <div>
            <MemberAccessControl
              agent={access.agent}
              group={access.group}
              environmentId={environmentId}
              disabled={access.disabled}
              onChange={access.onChange}
            />
          </div>
        )}
      </div>
      <div data-team-session-model-column className="flex min-w-0 shrink-0 items-center gap-1.5">
        <div className="min-w-0">
          <ProviderModelPicker
            environmentId={environmentId as EnvironmentId}
            activeInstanceId={activeInstanceId}
            model={agent.model}
            lockedProvider={activeEntry?.driverKind ?? null}
            instanceEntries={instanceEntries}
            modelOptionsByInstance={modelOptionsByInstance}
            size="sm"
            isComposerOwned
            disabled={modelLocked}
            triggerClassName="max-w-64 min-w-0"
            triggerLabel={sessionModelLabel(activeEntry?.models ?? [], agent.model)}
            triggerAriaLabel={gt("Model")}
            onInstanceModelChange={(instanceId, model) => {
              if (instanceId !== activeInstanceId) return;
              changeModel(model);
            }}
          />
        </div>
        {effortControl}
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
        {pastSessions.length === 0 ? null : (
          <Menu>
            <MenuTrigger
              render={
                <Button
                  size="xs"
                  variant="ghost"
                  className="ms-auto"
                  aria-label={gt("Sessions of {name}", { name: agent.name })}
                />
              }
            >
              <HistoryIcon className="size-3.5" />
              {past === null ? <T>Current session</T> : <T>Earlier session</T>}
              <ChevronDownIcon className="size-3" />
            </MenuTrigger>
            <MenuPopup align="end" className="max-w-80">
              <MenuItem onClick={() => setShownPast(null)}>
                <MenuItemLabel>{gt("Current session")}</MenuItemLabel>
              </MenuItem>
              {pastSessions.map((session) => (
                <MenuItem key={session.threadId} onClick={() => setShownPast(session)}>
                  <MenuItemLabel>
                    {session.task.trim() === "" ? gt("Earlier session") : shortTask(session.task)}
                  </MenuItemLabel>
                  <MenuItemDetail>{sessionEndedLabel(session.endedAt)}</MenuItemDetail>
                </MenuItem>
              ))}
            </MenuPopup>
          </Menu>
        )}
        <span
          className={`${pastSessions.length === 0 ? "ms-auto " : ""}inline-flex items-center gap-1 rounded-full bg-muted px-2 py-0.5 text-4xs text-muted-foreground`}
        >
          <EyeIcon className="size-3" />
          <T>Read-only</T>
        </span>
      </div>
      {thread === null ? (
        <>
          <p className="flex-1 py-6 text-center text-xs text-muted-foreground">
            <T>Loading the session…</T>
          </p>
          <div className="shrink-0 border-t border-border px-3 py-2">
            {statusRow}
            {modelBar}
          </div>
        </>
      ) : (
        // `data-chat-canvas` gives the timeline the gutters it has in a thread's own chat.
        <div
          key={ref.threadId}
          data-chat-canvas
          className="flex min-h-0 flex-1 flex-col [--chat-lane-inset-end:0px] [--chat-lane-inset-start:0px] [--chat-timeline-gutter:0px]"
        >
          <ReadOnlyThreadTimeline
            threadKey={threadKey(ref)}
            environmentId={environmentId as EnvironmentId}
            markdownCwd={cwd}
            projection={thread.projection}
            historyControls={historyControls}
            skipAppWrittenMinimap
            attachmentUrls={noAttachmentUrls}
            onImageExpand={ignore}
            onFileOpen={ignore}
            renderHtmlRender={() => null}
          >
            {() =>
              past !== null ? (
                // An earlier session: only its record, nothing that acts on the member now.
                <div className="chat-composer-lane shrink-0 pb-3">
                  <div className="chat-content-lane flex items-center gap-2 rounded-xl border border-dashed border-border bg-muted/40 px-3 py-2 text-3xs text-muted-foreground">
                    <HistoryIcon className="size-3.5 shrink-0" />
                    <span className="min-w-0 flex-1 truncate">
                      {gt("Earlier session of {name}, ended {time}.", {
                        name: agent.name,
                        time: sessionEndedLabel(past.endedAt),
                      })}
                    </span>
                    <Button size="xs" variant="outline" onClick={() => setShownPast(null)}>
                      <T>Current session</T>
                    </Button>
                  </div>
                </div>
              ) : (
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
                    {statusRow}
                  </div>
                  <div className="chat-content-lane">{modelBar}</div>
                </div>
              )
            }
          </ReadOnlyThreadTimeline>
        </div>
      )}
    </div>
  );
}
