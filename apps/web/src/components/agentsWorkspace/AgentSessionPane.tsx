import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import { scopeThreadRef } from "@ortres/client-runtime/environment";
import type { AgentProfileId, EnvironmentId, ProjectId, ThreadId } from "@ortres/contracts";
import { T, useGT } from "gt-react";
import { ArrowUpIcon, ChevronLeftIcon, InfoIcon } from "lucide-react";
import { useState } from "react";

import { newMessageId, newThreadId } from "~/lib/utils";
import { useQuietThreadShell } from "~/state/entities";
import { serverEnvironment } from "~/state/server";
import { threadEnvironment } from "~/state/threads";
import { useAtomCommand } from "~/state/use-atom-command";
import { useOrchestrationCommand } from "~/state/use-orchestration-command";
import { DEFAULT_INTERACTION_MODE } from "~/types";
import { Button } from "../ui/button";
import { Textarea } from "../ui/textarea";
import { toastManager } from "../ui/toast";
import { ConnectedWorkflowThreadPane } from "../workflows/WorkflowThreadPane";
import { agentProfileChangedSince } from "../chat/agentProfiles.logic";
import { useAgentProfiles } from "../chat/useAgentProfiles";
import { linkedAgentProfile, workspaceAgentProfileFields } from "./agentProfileLink";
import { sessionTitleFromMessage } from "./agentSessions";
import { resolveExecutionMode, runtimeModeForExecutionMode } from "./executionMode";
import { ProjectPickerMenu } from "./ProjectPickerMenu";
import type { WorkspaceAgent } from "./types";

export type AgentSessionView =
  | { readonly kind: "new" }
  | { readonly kind: "thread"; readonly environmentId: EnvironmentId; readonly threadId: ThreadId };

export interface AgentSessionProject {
  readonly key: string;
  readonly title: string;
  readonly subtitle: string;
  readonly project: { readonly id: string; readonly environmentId: string };
}

/** A session with a lone agent in the main pane: a blank chat that starts one, or one of them. */
export function AgentSessionPane({
  agent,
  view,
  projects,
  defaultProjectKey,
  modelLabel,
  onBack,
  onStarted,
  onLinkProfile,
}: {
  agent: WorkspaceAgent;
  view: AgentSessionView;
  /** Folders a new session can run in: those of the server the agent's profile lives on. */
  projects: ReadonlyArray<AgentSessionProject>;
  defaultProjectKey: string;
  modelLabel: string;
  onBack: () => void;
  onStarted: (environmentId: EnvironmentId, threadId: ThreadId) => void;
  onLinkProfile: (profileId: string) => void;
}) {
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <SessionBreadcrumb agentName={agent.name} view={view} onBack={onBack} />
      {view.kind === "thread" ? <ProfileUpdatedNote agentName={agent.name} view={view} /> : null}
      {view.kind === "thread" ? (
        <ConnectedWorkflowThreadPane
          key={view.threadId}
          threadRef={scopeThreadRef(view.environmentId, view.threadId)}
        />
      ) : (
        <NewAgentSession
          agent={agent}
          projects={projects}
          defaultProjectKey={defaultProjectKey}
          modelLabel={modelLabel}
          onStarted={onStarted}
          onLinkProfile={onLinkProfile}
        />
      )}
    </div>
  );
}

function SessionBreadcrumb({
  agentName,
  view,
  onBack,
}: {
  agentName: string;
  view: AgentSessionView;
  onBack: () => void;
}) {
  const gt = useGT();
  const shell = useQuietThreadShell(
    view.kind === "thread" ? scopeThreadRef(view.environmentId, view.threadId) : null,
  );
  const title = view.kind === "new" ? gt("New session") : shell?.title.trim() || gt("New session");
  return (
    <div className="flex min-w-0 items-center gap-1 border-b border-border px-3 py-1.5 text-xs">
      <Button size="xs" variant="ghost" onClick={onBack}>
        <ChevronLeftIcon className="size-3.5" />
        <T>Main chat</T>
      </Button>
      <span className="truncate text-muted-foreground">{agentName}</span>
      <span className="text-muted-foreground">›</span>
      <span className="min-w-0 truncate font-medium">{title}</span>
    </div>
  );
}

/** Shown until the next message, which is the first to carry the agent's new instructions. */
function ProfileUpdatedNote({
  agentName,
  view,
}: {
  agentName: string;
  view: Extract<AgentSessionView, { kind: "thread" }>;
}) {
  const gt = useGT();
  const shell = useQuietThreadShell(scopeThreadRef(view.environmentId, view.threadId));
  const profiles = useAgentProfiles(view.environmentId);
  const profile = profiles?.find((candidate) => candidate.id === shell?.agentProfileId);
  if (shell === null || profile === undefined) return null;
  if (!agentProfileChangedSince(profile, shell.latestUserMessageAt ?? shell.createdAt)) return null;
  return (
    <div
      role="status"
      className="flex items-center gap-1.5 border-b border-border bg-info/8 px-3 py-1.5 text-3xs text-info-foreground"
    >
      <InfoIcon aria-hidden className="size-3.5 shrink-0" />
      {gt("Instructions updated. {name}'s next reply here follows them.", { name: agentName })}
    </div>
  );
}

function NewAgentSession({
  agent,
  projects,
  defaultProjectKey,
  modelLabel,
  onStarted,
  onLinkProfile,
}: {
  agent: WorkspaceAgent;
  projects: ReadonlyArray<AgentSessionProject>;
  defaultProjectKey: string;
  modelLabel: string;
  onStarted: (environmentId: EnvironmentId, threadId: ThreadId) => void;
  onLinkProfile: (profileId: string) => void;
}) {
  const gt = useGT();
  const [text, setText] = useState("");
  const [projectKey, setProjectKey] = useState(defaultProjectKey);
  const [busy, setBusy] = useState(false);
  const createProfile = useAtomCommand(serverEnvironment.createAgentProfile, {
    label: "agent session profile create",
  });
  const startTurn = useOrchestrationCommand(threadEnvironment.startTurn, {
    reportFailure: false,
  });
  // Every folder offered here is on the server that holds the agent's profile.
  const profiles = useAgentProfiles(
    (projects[0]?.project.environmentId ?? null) as EnvironmentId | null,
  );
  const chosen =
    projects.find((candidate) => candidate.key === projectKey) ??
    projects.find((candidate) => candidate.key === defaultProjectKey) ??
    projects[0];

  const fail = (title: string, detail: unknown) =>
    toastManager.add({ type: "error", title, description: String(detail) });

  const send = async () => {
    const message = text.trim();
    if (message.length === 0 || busy || chosen === undefined) return;
    const environmentId = chosen.project.environmentId as EnvironmentId;
    setBusy(true);
    // A session carries the agent through its profile, so an agent without one, or whose profile
    // was deleted, gets one now.
    let profileId = profiles === null ? agent.profileId : linkedAgentProfile(agent, profiles)?.id;
    if (profileId === undefined) {
      const created = await createProfile({
        environmentId,
        input: workspaceAgentProfileFields(agent),
      });
      if (created._tag === "Failure") {
        setBusy(false);
        if (!isAtomCommandInterrupted(created)) {
          fail(gt("Could not start the session"), squashAtomCommandFailure(created));
        }
        return;
      }
      profileId = created.value.profile.id;
      onLinkProfile(profileId);
    }
    const threadId = newThreadId();
    const at = new Date().toISOString();
    const title = sessionTitleFromMessage(message);
    const runtimeMode = runtimeModeForExecutionMode(resolveExecutionMode(agent, null));
    const modelSelection = { instanceId: agent.providerInstanceId, model: agent.model } as never;
    const result = await startTurn({
      environmentId,
      input: {
        threadId,
        message: { messageId: newMessageId(), role: "user", text: message, attachments: [] },
        modelSelection,
        runtimeMode,
        interactionMode: DEFAULT_INTERACTION_MODE,
        titleSeed: title,
        bootstrap: {
          createThread: {
            projectId: chosen.project.id as ProjectId,
            title,
            modelSelection,
            runtimeMode,
            interactionMode: DEFAULT_INTERACTION_MODE,
            branch: null,
            worktreePath: null,
            createdAt: at,
            agentProfileId: profileId as AgentProfileId,
          },
        },
        createdAt: at,
      },
    });
    setBusy(false);
    if (result._tag === "Failure") {
      fail(gt("Could not start the session"), squashAtomCommandFailure(result));
      return;
    }
    setText("");
    onStarted(environmentId, threadId);
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-4 p-6">
      <p className="text-sm font-medium text-muted-foreground">
        {gt("What should {name} work on?", { name: agent.name })}
      </p>
      <div className="w-full max-w-2xl rounded-xl border border-border bg-background p-2 shadow-xs">
        <Textarea
          aria-label={gt("Message {name}", { name: agent.name })}
          placeholder={gt("Message {name}…", { name: agent.name })}
          value={text}
          disabled={busy}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
            event.preventDefault();
            void send();
          }}
        />
        <div className="mt-1.5 flex items-center gap-1.5">
          <ProjectPickerMenu
            choices={projects}
            selectedKey={chosen?.key}
            onSelect={setProjectKey}
            disabled={busy}
          />
          {projects.length === 1 && chosen !== undefined ? (
            <span className="truncate px-1 text-3xs text-muted-foreground">{chosen.title}</span>
          ) : null}
          <span className="truncate rounded-full border border-border/70 px-2 py-0.5 text-3xs text-muted-foreground">
            {modelLabel}
          </span>
          <Button
            aria-label={gt("Send")}
            className="ms-auto"
            size="icon-sm"
            disabled={busy || text.trim().length === 0 || chosen === undefined}
            onClick={() => void send()}
          >
            <ArrowUpIcon className="size-4" />
          </Button>
        </div>
      </div>
    </div>
  );
}
