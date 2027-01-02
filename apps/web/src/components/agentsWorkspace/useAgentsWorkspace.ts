/* oxlint-disable t3code/no-manual-memo, t3code/no-unreasoned-state-sync -- Workspace state persists to localStorage and ticks on a timer outside React. */
import { useAtomValue } from "@effect/atom-react";
import { msg } from "gt-react";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import { squashAtomCommandFailure } from "@ortres/client-runtime/state/runtime";
import { TEAM_WORKSPACE_STATE_MAX_LENGTH, type ServerProvider } from "@ortres/contracts";
import { buildTemporaryWorktreeBranchName } from "@ortres/shared/git";

import { m } from "~/i18n/messages";
import { newMessageId, newThreadId } from "~/lib/utils";
import { useQuietThreadShells } from "~/state/entities";
import { serverEnvironment } from "~/state/server";
import { threadEnvironment } from "~/state/threads";
import { vcsEnvironment } from "~/state/vcs";
import { useStableCallback } from "../../hooks/useStableCallback";
import { useAtomCommand } from "~/state/use-atom-command";
import { useOrchestrationCommand } from "~/state/use-orchestration-command";
import { DEFAULT_INTERACTION_MODE } from "~/types";
import { toastManager } from "../ui/toast";

import {
  hasActiveAgents,
  hasSimulatedWork,
  orchestrationTick,
  pauseAgents,
  resetAgents,
  resumeAgents,
  workspaceStats,
} from "./orchestration";
import {
  canChangeAgentModel,
  updateAgentModelInWorkspace,
  type AgentModelChange,
} from "./agentModelLock";
import { duplicateAgent } from "./agentCopy";
import { canAgentMessage } from "./workspaceChat";
import {
  type AgentsWorkspaceState,
  type EdgeCondition,
  type EdgeKind,
  type WorkspaceAgent,
  type WorkspaceEdge,
  type WorkspaceGroup,
  type WorkspaceGroupRequest,
  type WorkspaceMessage,
  type WorkspaceTask,
  type WorkspaceViewport,
} from "./types";
import { enforceTeamManagers, swapManagerPlaces, teamManagerId } from "./teamManager";
import { resolveExecutionMode, runtimeModeForExecutionMode } from "./executionMode";
import { agentEffortSelection } from "./agentEffort";
import {
  DELETED_TEAM_TTL_MS,
  isAgentInDeletedGroup,
  isGroupDeleted,
  purgeDeletedGroups,
  purgedMemberSessions,
  purgedSessionThreadIds,
  restoreGroupWithFreeName,
  softDeleteGroup,
} from "./teamDeletion";
import {
  removePurgedMemberWorktrees,
  resolvePurgedMemberWorktreeTargets,
  type PurgedMemberSession,
  type PurgedMemberWorktreeTarget,
  WORKTREE_RELEASE_RETRY_MS,
} from "./teamDeletionWorktrees";
import {
  completeTeamTask as completeTeamTaskInState,
  finalizeGroupRequests,
  freeMemberNames,
  chainAbove,
  handoffTurnText,
  failStrandedHandoffs,
  failUnstartedTask,
  startingRequestIds,
  workingMembers,
  markRequestDispatched,
  markStopRequested,
  preparedTurn,
  providerChangedForSession,
  providerSwitchSummary,
  repliesBlock,
  inboxTurn,
  failedRequestForAgent,
  interruptedMembers,
  isAgentBusy,
  mergeDeferredTurns,
  mentionTurns,
  nextStepMembers,
  reportBackTurn,
  resumableTask,
  retireOrphanedRequest,
  stoppedWorkTakenBy,
  takeoverTurnText,
  turnHeading,
  sendHandsOutWork,
  sessionTurnText,
  settleGroupRequest,
  standaloneTurnText,
  startGroupRequest,
  resumeMembers,
  stoppedTaskIds,
  teamChatStopReason,
  TEAM_CANCEL_STOP_REASON,
  type DeferredTurn,
  type InboxOptions,
  type InboxTurn,
} from "./groupChat";
import { idleManagerTurn, teamStandsIdle } from "./idleManager";
import { addTeamToState, removeAgentFromTeamInState } from "./teamWorkspace";
import { TEAM_SESSION_THREAD_TAG } from "./teamSessionTag";
import { workspaceAgentProfileFields } from "./agentProfileLink";
import { useRetiredTeamSessions } from "./useRetiredTeamSessions";
import { managerSettings, managerWakeDelaySeconds } from "./managerPackage";
import {
  memberTaskSettled,
  needsOwnWorktree,
  recoveryWorktree,
  releasableMemberWorktree,
  samePath,
  withKeptWorktree,
  withKeptWorktreeGone,
  withWorktreeRemoved,
  worktreeToReuse,
} from "./memberWorktrees";
import { applyMermaidWorkflow, extractMermaidBlock } from "./workflowMermaid";
import {
  publishWorkspaceCompletion,
  workspaceCompletionForSettledRequest,
} from "./workspaceCompletionNotifications";
import {
  addWorkflowEdgeToState,
  removeWorkflowEdgeFromState,
  updateWorkflowEdgeInState,
} from "./workflowEdits";
import { teamWorkflowLockReasonForGroup } from "./workflowLock";
import {
  applyQueueOps,
  managerWakes,
  queueDispatch,
  requestsToRetry,
  queuedTaskText,
  takeQueuedTask,
  type QueueOp,
} from "./taskQueue";
import {
  COMPACT_COMMAND,
  COMPACTED_STATUS,
  continueTurnText,
  continuesAfterProcessLoss,
  holdInterruptedRequest,
  joinUnfinishedReply,
  noReportFailure,
  recoveryStep,
  resumeStoppedRequest,
  shouldNudgeCutOff,
  shouldNudgeUnfinished,
  unfinishedReason,
  waitsForContinue,
  type RecoveryStep,
  type RunFailure,
} from "./stoppedRecovery";
import {
  batchDeadline,
  pendingBatches,
  queueBatchedMessage,
  rescheduleWaits,
  unsendWaitingMessage,
  replyDelaySeconds,
} from "./replyBatching";
import {
  addTombstones,
  applyTaskPlanProposal,
  applyWorkflowProposal,
  resolveFirstServerRead,
  type FirstServerRead,
  managerTurnGroupIds,
  mergeTeamWorkspaceFromServer,
  withoutRemovedTasks,
  rollbackWorkflowToServer,
  resolveWorkspaceOnLoad,
} from "./teamWorkspaceSync";
import {
  busyConversationIds,
  INITIAL_MESSAGE_PAGE,
  OLDER_MESSAGE_PAGE,
  trimToHotWindow,
} from "./messagePaging";
import { isStarterTeamWorkspace, newId, nowIso, parseWorkspaceState } from "./workspaceData";
import {
  emptyWorkspace,
  workspaceLocalStore,
  type LocalWorkspaceLoad,
  type WorkspaceLocalStore,
} from "./workspaceLocalStore";
import { fitWorkspaceSaveJson, retainWorkspaceState } from "./workspaceRetention";
import {
  createWorkspaceSaveScheduler,
  workOutIds,
  workSettled,
  type WorkspaceSaveScheduler,
} from "./workspaceSave";
import { applyTeamCancels, type TeamCancel } from "./teamCancel";
import { applyRuleChanges, type TeamRuleChange } from "./teamUserRules";
import { keepStoppedTurnChanges } from "./stoppedTurnChanges";
import {
  TEAM_CARD_RETURNED_REASON,
  arriveReturnedCards,
  returnTeamCards,
  type TeamReturn,
} from "./teamReturn";
import type { TeamTaskMark } from "./teamTaskMark";
import type { TeamSend } from "./teamSend";
import { withTaskCards } from "./taskCards";
import { isTeamHeldSinceStart, startupHoldScope, teamStartupHold } from "./teamStartupHold";
import {
  addAgentToWorkspace,
  removeAgentsFromWorkspace,
  updateAgentInWorkspace,
  workflowLockedSave,
  workspaceSaveResult,
  type WorkspaceSaveResult,
} from "./workspaceState";
/** The agent with its session link removed, so its next request starts a fresh session. */
function withoutThread(agent: WorkspaceAgent): WorkspaceAgent {
  const {
    threadId: _threadId,
    sessionTagged: _sessionTagged,
    worktreeRemoved: _worktreeRemoved,
    ...rest
  } = agent;
  return rest;
}

function randomHex(byteLength: number): string {
  const bytes = crypto.getRandomValues(new Uint8Array(byteLength));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export type InspectorTab = "chat" | "context" | "worktree" | "files" | "tasks" | "settings";

/** How many times a save refused for a stale revision is merged and sent again. */
const SAVE_CONFLICT_RETRIES = 5;

/** The key of one team-and-agent wait in the reply-batching timers. */
const batchKey = (groupId: string, agentId: string) => `${groupId}|${agentId}`;

/** A running request's lease; renewed well before it expires while its tab is alive. */
const REQUEST_LEASE_MS = 60_000;
const REQUEST_LEASE_RENEW_MS = 20_000;

export function useAgentsWorkspace(input: {
  environmentId: string;
  projectId: string;
  workspaceRoot: string;
  /** The project folder is a Git repository, so members can work in worktrees. */
  isGitRepo?: boolean;
  /** The Git status query has settled (succeeded or failed), so `isGitRepo` is final. */
  gitStatusResolved?: boolean;
  /** Whether a provider instance's harness offers `/compact`. */
  canCompact?: (providerInstanceId: string) => boolean;
  /** Providers and their model capabilities, for applying an agent's saved effort. */
  providers?: ReadonlyArray<ServerProvider>;
  /** The conversation on screen; it keeps its full history in memory. */
  openConversationId?: string | null;
  /** Where the browser copy lives; IndexedDB unless a test passes another. */
  localStore?: WorkspaceLocalStore;
}) {
  const hookInput = input;
  const localStore = input.localStore ?? workspaceLocalStore;
  const localStoreRef = useRef(localStore);
  const openConversationRef = useRef(input.openConversationId ?? null);
  useEffect(() => {
    openConversationRef.current = input.openConversationId ?? null;
  }, [input.openConversationId]);
  const [initialLoad, setInitialLoad] = useState<LocalWorkspaceLoad | null>(null);
  const [state, setRenderedState] = useState<AgentsWorkspaceState>(() =>
    emptyWorkspace(input.projectId),
  );
  const stateRef = useRef(state);
  /**
   * Every change goes through here and lands in `stateRef` at once, updaters included. A render
   * must never copy an older state back over it: requests started meanwhile were lost that way.
   */
  const writeState = useRef(
    (update: AgentsWorkspaceState | ((current: AgentsWorkspaceState) => AgentsWorkspaceState)) => {
      // Every new task gets its board card here, wherever in the team chat it was made.
      // A card taken back goes to To do here, as soon as its run has ended for any reason.
      const next = arriveReturnedCards(
        withTaskCards(typeof update === "function" ? update(stateRef.current) : update),
      );
      stateRef.current = next;
      setRenderedState(next);
    },
  );
  /** The same writer as a stable function, for callers outside this hook. */
  const [setState] = useState(
    () =>
      (update: AgentsWorkspaceState | ((current: AgentsWorkspaceState) => AgentsWorkspaceState)) =>
        writeState.current(update),
  );
  /** Saving needs orchestration:operate; without it the whole workspace is read-only. */
  const canOperate = useAtomValue(
    serverEnvironment.saveTeamWorkspace.permissionAtom(input.environmentId as never),
  );
  const [saveError, setSaveError] = useState<string | null>(null);
  const [serverReady, setServerReady] = useState(false);
  // Work a reload left behind waits for the server copy and a settled Git status: dispatching
  // before either loads sends a stale queued task and starts the session outside a worktree.
  const restoredWorkReady = serverReady && hookInput.gitStatusResolved === true;
  // Nothing a team left behind starts when the app opens: every team that exists then waits for
  // the user's Continue all (or Continue, Resume, Retry, or a new message) before any queued task,
  // wake, retry or hand-off goes out. See teamStartupHold.
  const holdScope = startupHoldScope(input.environmentId, input.projectId);
  // Re-renders when a team is let go, so heldTeamIds below is current.
  useSyncExternalStore(teamStartupHold.subscribe, teamStartupHold.version);
  const isTeamHeld = useCallback(
    (groupId: string) =>
      isTeamHeldSinceStart(teamStartupHold, holdScope, stateRef.current, groupId),
    [holdScope],
  );
  /** What a held team's settled runs would have started (hand-offs, report-backs, take-overs). */
  const heldFollowUps = useRef(new Map<string, Array<() => void>>());
  const [heldFollowUpCounts, setHeldFollowUpCounts] = useState<ReadonlyMap<string, number>>(
    () => new Map(),
  );
  const countHeldFollowUps = useCallback(() => {
    setHeldFollowUpCounts(
      new Map([...heldFollowUps.current].map(([groupId, runs]) => [groupId, runs.length])),
    );
  }, []);
  /** Runs `run` now, or once the user lets a held team go. */
  const holdFollowUp = useCallback(
    (groupId: string, run: () => void) => {
      if (!isTeamHeld(groupId)) {
        run();
        return;
      }
      heldFollowUps.current.set(groupId, [...(heldFollowUps.current.get(groupId) ?? []), run]);
      countHeldFollowUps();
    },
    [countHeldFollowUps, isTeamHeld],
  );
  /** Conversations whose server history has messages older than the page the browser holds. */
  const [olderConversations, setOlderConversations] = useState<ReadonlySet<string>>(new Set());
  const olderConversationsRef = useRef(olderConversations);
  const initialState = useRef(state);
  /** The message lists of the last save the server confirmed; unchanged ones are not re-sent. */
  const confirmedMessages = useRef<AgentsWorkspaceState["messages"] | null>(null);
  /** Cards taken off the board here, as they were then; the server copy can still have them. */
  const removedTasks = useRef(new Map<string, WorkspaceTask>());
  const saveJson = useCallback(
    (snapshot: AgentsWorkspaceState) =>
      fitWorkspaceSaveJson(snapshot, confirmedMessages.current, TEAM_WORKSPACE_STATE_MAX_LENGTH),
    [],
  );
  // A save only needs to tell the user once per failure streak; a successful save re-arms it.
  const saveFailureReported = useRef(false);
  const reportBackgroundSave = useCallback((saved: WorkspaceSaveResult) => {
    if (saved.ok) {
      saveFailureReported.current = false;
      setSaveError(null);
      return;
    }
    if (saveFailureReported.current) return;
    saveFailureReported.current = true;
    toastManager.add({
      type: "error",
      title: m("The save failed. Try reconnecting and saving again."),
      ...(saved.message === null ? {} : { description: saved.message }),
    });
  }, []);
  // A permanent team delete removes its members' worktrees. Capture the sessions before the purge
  // drops their agents, then wait for the thread shells that carry each worktree path.
  const threadShells = useQuietThreadShells();
  const threadShellsRef = useRef(threadShells);
  const updateThreadMetadata = useStableCallback(
    useOrchestrationCommand(threadEnvironment.updateMetadata, { reportFailure: false }),
  );
  const removeWorktree = useStableCallback(
    useAtomCommand(vcsEnvironment.removeWorktree, { reportFailure: false }),
  );
  const pendingPurgedWorktrees = useRef(new Map<string, PurgedMemberSession>());
  const purgedWorktreeGroups = useRef(new Map<string, WorkspaceGroup>());
  const flushPurgedMemberWorktrees = useCallback(() => {
    if (hookInput.isGitRepo !== true) return;
    const pending = pendingPurgedWorktrees.current;
    const resolved: PurgedMemberSession[] = [];
    for (const [threadId, session] of pending) {
      const shell = threadShellsRef.current.find(
        (candidate) =>
          candidate.environmentId === hookInput.environmentId && candidate.id === threadId,
      );
      // The shell is still loading: try again when it arrives.
      if (shell === undefined) continue;
      pending.delete(threadId);
      resolved.push(session);
    }
    if (resolved.length === 0) return;
    const targets = resolvePurgedMemberWorktreeTargets(
      { groups: [...purgedWorktreeGroups.current.values()] },
      resolved,
      threadShellsRef.current
        .filter((shell) => shell.environmentId === hookInput.environmentId)
        .map((shell) => ({ id: shell.id, worktreePath: shell.worktreePath ?? null })),
      hookInput.workspaceRoot,
    );
    if (targets.length === 0) return;
    const environmentId = hookInput.environmentId as never;
    const attempt = async (target: PurgedMemberWorktreeTarget): Promise<boolean> => {
      for (let index = 0; ; index += 1) {
        if (index > 0) {
          const delay = WORKTREE_RELEASE_RETRY_MS[index - 1];
          if (delay === undefined) return false;
          await new Promise<void>((resolve) => setTimeout(resolve, delay));
        }
        const removed = await removeWorktree({
          environmentId,
          input: { cwd: hookInput.workspaceRoot, path: target.path, force: false },
        });
        if (removed._tag === "Success") return true;
      }
    };
    void removePurgedMemberWorktrees({
      targets,
      remove: attempt,
      onRemoved: async (target) => {
        await updateThreadMetadata({
          environmentId,
          input: { threadId: target.threadId as never, worktreePath: null, branch: null },
        });
      },
      onKept: (target) => {
        toastManager.add({
          type: "error",
          title: m("Kept {name}'s worktree", { name: target.agentName }),
          description: m("It has uncommitted changes or is still in use. Its branch is kept."),
        });
      },
    });
  }, [
    hookInput.environmentId,
    hookInput.isGitRepo,
    hookInput.workspaceRoot,
    removeWorktree,
    updateThreadMetadata,
  ]);
  const capturePurgedMemberSessions = useCallback(
    (current: AgentsWorkspaceState, now: number) => {
      const sessions = purgedMemberSessions(current, now);
      if (sessions.length === 0) return;
      for (const session of sessions) {
        pendingPurgedWorktrees.current.set(session.threadId, session);
        const group = current.groups.find((candidate) => candidate.id === session.groupId);
        if (group !== undefined) purgedWorktreeGroups.current.set(group.id, group);
      }
      flushPurgedMemberWorktrees();
    },
    [flushPurgedMemberWorktrees],
  );
  // Thread shells arrive after the workspace document, so a purge captured earlier runs then.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- follows server-owned thread shells
  useEffect(() => {
    threadShellsRef.current = threadShells;
    flushPurgedMemberWorktrees();
  }, [flushPurgedMemberWorktrees, threadShells]);
  // A long-lived team keeps its recent history, not every task and message it ever made.
  // oxlint-disable react/exhaustive-effect-dependencies -- retention trims over-cap state, then the next run is a no-op
  useEffect(() => {
    writeState.current((current) => retainWorkspaceState(current));
  }, [state]);
  // oxlint-enable react/exhaustive-effect-dependencies
  useEffect(() => {
    olderConversationsRef.current = olderConversations;
  }, [olderConversations]);
  const getTeamWorkspace = useAtomCommand(serverEnvironment.getTeamWorkspace, {
    reportFailure: false,
  });
  const saveTeamWorkspace = useAtomCommand(serverEnvironment.saveTeamWorkspace, {
    reportFailure: false,
  });
  const claimTeamWorkspaceRequest = useAtomCommand(serverEnvironment.claimTeamWorkspaceRequest, {
    reportFailure: false,
  });
  const releaseTeamWorkspaceRequest = useAtomCommand(
    serverEnvironment.releaseTeamWorkspaceRequest,
    { reportFailure: false },
  );
  const moveTeamWorkspaceTeam = useAtomCommand(serverEnvironment.moveTeamWorkspaceTeam, {
    reportFailure: false,
  });
  /** This tab's id for request leases; a reload counts as a new client. */
  const reactId = useId();
  const clientId = useRef(`client-${reactId}`);
  const startThreadTurn = useOrchestrationCommand(threadEnvironment.startTurn, {
    reportFailure: false,
  });
  const startThreadTurnRef = useRef(startThreadTurn);
  const setThreadTag = useOrchestrationCommand(threadEnvironment.setTag, {
    reportFailure: false,
  });
  const setThreadTagRef = useRef(setThreadTag);
  const interruptThreadTurn = useOrchestrationCommand(threadEnvironment.interruptTurn, {
    reportFailure: false,
  });
  const interruptThreadTurnRef = useRef(interruptThreadTurn);
  // The latest queue dispatch, for callbacks declared before it (a member's Resume).
  const dispatchQueueRef = useRef<(groupId: string) => void>(() => undefined);
  // The latest idle check, for hand-offs and take-overs that got no lease.
  const wakeIdleManagerRef = useRef<(groupId: string, letGo?: boolean) => void>(() => undefined);
  // The latest read of what waits for an agent, for its Resume.
  const readWaitingTurnsRef = useRef<(groupId: string, agentId: string) => void>(() => undefined);
  // The latest release of a team held since the app started (see teamStartupHold).
  const releaseTeamRef = useRef<(groupId: string) => void>(() => undefined);
  // The latest settle, for runs a manager's cancel ends from inside a settle.
  const settleGroupSessionRequestRef = useRef<
    (
      requestId: string,
      outcome: {
        succeeded: boolean;
        text: string;
        status?: string;
        turnMessageId?: string;
        failure?: RunFailure;
        worktreePath?: string | null;
        worktreeBranch?: string | null;
      },
    ) => void
  >(() => undefined);
  const deleteThread = useOrchestrationCommand(threadEnvironment.delete, {
    reportFailure: false,
  });
  const deleteThreadRef = useRef(deleteThread);
  const resumeThreadQueue = useOrchestrationCommand(threadEnvironment.resumeThreadQueue, {
    reportFailure: false,
  });
  const resumeThreadQueueRef = useRef(resumeThreadQueue);
  const cancelQueuedRun = useOrchestrationCommand(threadEnvironment.cancelQueuedRun, {
    reportFailure: false,
  });
  const cancelQueuedRunRef = useRef(cancelQueuedRun);
  const createWorktree = useAtomCommand(vcsEnvironment.createWorktree, { reportFailure: false });
  const createWorktreeRef = useRef(createWorktree);
  const createRef = useAtomCommand(vcsEnvironment.createRef, { reportFailure: false });
  const createRefRef = useRef(createRef);
  const readStatus = useAtomCommand(vcsEnvironment.refreshLocalStatusForPicker, {
    reportFailure: false,
  });
  const readStatusRef = useRef(readStatus);
  const createAgentProfile = useAtomCommand(serverEnvironment.createAgentProfile, {
    reportFailure: false,
  });
  const createAgentProfileRef = useRef(createAgentProfile);
  // `useAtomCommand` returns a fresh function per render; keep the commands out
  // of effect dependencies so a render cannot restart a load or a save timer.
  const getTeamWorkspaceRef = useRef(getTeamWorkspace);
  const saveTeamWorkspaceRef = useRef(saveTeamWorkspace);
  const claimTeamWorkspaceRequestRef = useRef(claimTeamWorkspaceRequest);
  const releaseTeamWorkspaceRequestRef = useRef(releaseTeamWorkspaceRequest);
  useEffect(() => {
    getTeamWorkspaceRef.current = getTeamWorkspace;
    saveTeamWorkspaceRef.current = saveTeamWorkspace;
    claimTeamWorkspaceRequestRef.current = claimTeamWorkspaceRequest;
    releaseTeamWorkspaceRequestRef.current = releaseTeamWorkspaceRequest;
    startThreadTurnRef.current = startThreadTurn;
    createAgentProfileRef.current = createAgentProfile;
    setThreadTagRef.current = setThreadTag;
    interruptThreadTurnRef.current = interruptThreadTurn;
    deleteThreadRef.current = deleteThread;
    resumeThreadQueueRef.current = resumeThreadQueue;
    cancelQueuedRunRef.current = cancelQueuedRun;
    createWorktreeRef.current = createWorktree;
    createRefRef.current = createRef;
    readStatusRef.current = readStatus;
  });

  /** Takes the server lease for one group request; only the holder may run or answer it. */
  const claimGroupRequest = useCallback(
    async (requestId: string, ttlMs?: number): Promise<boolean> => {
      const result = await claimTeamWorkspaceRequestRef.current({
        environmentId: input.environmentId as never,
        input: {
          projectId: input.projectId as never,
          requestId,
          clientId: clientId.current,
          ...(ttlMs === undefined ? {} : { ttlMs }),
        },
      });
      return result._tag === "Success" && result.value.claimed;
    },
    [input.environmentId, input.projectId],
  );

  /** Gives the lease back, or records that the request already has its one final answer. */
  const releaseGroupRequest = useCallback(
    async (requestId: string, settled: boolean): Promise<void> => {
      await releaseTeamWorkspaceRequestRef.current({
        environmentId: input.environmentId as never,
        input: {
          projectId: input.projectId as never,
          requestId,
          clientId: clientId.current,
          settled,
        },
      });
    },
    [input.environmentId, input.projectId],
  );

  /** Starts a team message the server holds in a member's queue (it holds them after a restart). */
  const startQueuedTurn = useCallback(
    (threadId: string, runId: string) => {
      void resumeThreadQueueRef.current({
        environmentId: hookInput.environmentId as never,
        input: { threadId: threadId as never, runId: runId as never },
      });
    },
    [hookInput.environmentId],
  );

  /** Takes a team message that never started out of a member's queue (Stop before it ran). */
  const cancelQueuedTurn = useCallback(
    (threadId: string, runId: string) => {
      void cancelQueuedRunRef.current({
        environmentId: hookInput.environmentId as never,
        input: { threadId: threadId as never, runId: runId as never },
      });
    },
    [hookInput.environmentId],
  );

  const markWorktreeRemoved = useCallback((agentId: string, removed: boolean) => {
    stateRef.current = withWorktreeRemoved(stateRef.current, agentId, removed);
    writeState.current((current) => withWorktreeRemoved(current, agentId, removed));
  }, []);

  /**
   * Keeps the worktree a member's session ran in for its next task, instead of removing it: a
   * member then holds one worktree however many tasks it does (see startBranchInKeptWorktree).
   */
  const keepMemberWorktree = useCallback(
    (
      request: WorkspaceGroupRequest,
      worktreePath: string | null | undefined,
      finished: boolean,
    ) => {
      if (hookInput.isGitRepo !== true) return;
      if (
        worktreePath === null ||
        worktreePath === undefined ||
        !releasableMemberWorktree(stateRef.current, request, worktreePath, hookInput.workspaceRoot)
      ) {
        return;
      }
      const kept = { path: worktreePath, finished };
      stateRef.current = withKeptWorktree(stateRef.current, request.agentId, kept);
      writeState.current((current) => withKeptWorktree(current, request.agentId, kept));
    },
    [hookInput.isGitRepo, hookInput.workspaceRoot],
  );

  /**
   * Starts a new branch, from what the project folder has checked out, in the worktree a member
   * kept. Returns the branch it left too, so the member can merge its last work into a task that
   * builds on it. "dirty" when it holds uncommitted work (it then stays as it is), null when it
   * could not be used (the member forgets it).
   */
  const startBranchInKeptWorktree = useCallback(
    async (
      agentId: string,
      path: string,
    ): Promise<
      { path: string; branch: string; previousBranch: string | null } | "dirty" | null
    > => {
      const environmentId = hookInput.environmentId as never;
      const forget = () => {
        stateRef.current = withKeptWorktree(stateRef.current, agentId, null);
        writeState.current((current) => withKeptWorktree(current, agentId, null));
        return null;
      };
      const kept = await readStatusRef.current({ environmentId, input: { cwd: path } });
      if (kept._tag === "Success" && !kept.value.isRepo) {
        stateRef.current = withKeptWorktreeGone(stateRef.current, agentId);
        writeState.current((current) => withKeptWorktreeGone(current, agentId));
        return null;
      }
      if (kept._tag !== "Success") return forget();
      if (kept.value.hasWorkingTreeChanges) return "dirty";
      const project = await readStatusRef.current({
        environmentId,
        input: { cwd: hookInput.workspaceRoot },
      });
      const startPoint =
        project._tag === "Success"
          ? (project.value.refName ?? project.value.headCommit)
          : undefined;
      if (startPoint === undefined) return forget();
      const branch = buildTemporaryWorktreeBranchName(randomHex);
      const created = await createRefRef.current({
        environmentId,
        input: {
          cwd: path,
          refName: branch as never,
          startPoint: startPoint as never,
          switchRef: true,
          // The last task's build output (cargo's target can reach gigabytes) is not this task's.
          clearCaches: true,
        },
      });
      if (created._tag !== "Success") return forget();
      const reused = { path, finished: false };
      stateRef.current = withKeptWorktree(stateRef.current, agentId, reused);
      writeState.current((current) => withKeptWorktree(current, agentId, reused));
      return { path, branch, previousBranch: kept.value.refName ?? null };
    },
    [hookInput.environmentId, hookInput.workspaceRoot],
  );

  // A team deleted with its sessions takes its members' threads along when it is purged.
  // Read before the purge, which drops the agents that name the threads.
  const deleteExpiredSessions = useCallback(
    (current: AgentsWorkspaceState, now: number) => {
      for (const threadId of purgedSessionThreadIds(current, now)) {
        void deleteThreadRef.current({
          environmentId: input.environmentId as never,
          input: { threadId: threadId as never },
        });
      }
    },
    [input.environmentId],
  );

  // Sessions members left for new ones are archived once idle and deleted after a while.
  useRetiredTeamSessions({
    state,
    setState,
    environmentId: input.environmentId,
    projectId: input.projectId,
    enabled: serverReady && canOperate,
  });

  // Team members' sessions are real threads; tag each one once so the chat page's sidebar keeps
  // them out (they are watched here). This also tags sessions made before the tag existed.
  const taggingRef = useRef<Set<string>>(new Set());
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- tags server threads, then records it
  useEffect(() => {
    for (const agent of state.agents) {
      const threadId = agent.threadId;
      if (threadId === undefined || agent.sessionTagged === true) continue;
      if (taggingRef.current.has(threadId)) continue;
      taggingRef.current.add(threadId);
      void Promise.resolve(
        setThreadTagRef.current({
          environmentId: input.environmentId as never,
          input: { threadId: threadId as never, tag: TEAM_SESSION_THREAD_TAG, tagged: true },
        }),
      ).then((result) => {
        taggingRef.current.delete(threadId);
        if (result._tag !== "Success") return;
        writeState.current((latest) => ({
          ...latest,
          agents: latest.agents.map((candidate) =>
            candidate.threadId === threadId ? { ...candidate, sessionTagged: true } : candidate,
          ),
        }));
      });
    }
  }, [input.environmentId, state.agents]);
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(new Set());
  const [activeAgentId, setActiveAgentId] = useState<string | null>(null);
  // The browser copy is read from IndexedDB once; the server read below waits for it.
  const initialProject = useRef({ projectId: input.projectId, workspaceRoot: input.workspaceRoot });
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- loads the IndexedDB copy once
  useEffect(() => {
    let cancelled = false;
    const { projectId, workspaceRoot } = initialProject.current;
    void localStoreRef.current.load(projectId, workspaceRoot).then((local) => {
      if (cancelled) return;
      initialState.current = local.state;
      stateRef.current = local.state;
      writeState.current(local.state);
      setActiveAgentId((current) => current ?? local.state.agents[0]?.id ?? null);
      setInitialLoad(local);
    });
    return () => {
      cancelled = true;
    };
  }, []);
  const [connectMode, setConnectMode] = useState(false);
  const [showDependenciesOnly, setShowDependenciesOnly] = useState(false);
  const saveSchedulerRef = useRef<WorkspaceSaveScheduler | null>(null);
  const workOutRef = useRef<ReadonlySet<string>>(new Set());
  /** Only the latest queued save may clear the local pending-edits marker. */
  const saveGeneration = useRef(0);
  /** The revision this tab last read; every save echoes it so the server can reject a stale write. */
  const serverRevision = useRef<string | null>(null);
  /**
   * Server reads and saves of this tab, one at a time. Side by side they share a revision, so a
   * team whose members all start at once had its own saves refused by each other.
   */
  const saveLane = useRef<Promise<unknown>>(Promise.resolve());
  const inSaveLane = useCallback(<T>(work: () => Promise<T>): Promise<T> => {
    const run = saveLane.current.then(work);
    saveLane.current = run.catch(() => undefined);
    return run;
  }, []);
  /**
   * The state to save once a queued save's turn comes, so an older one never lands over a newer
   * one. A tab that moved to another project meanwhile still saves the document it queued.
   */
  const latestForProject = useCallback(
    (queued: AgentsWorkspaceState) =>
      stateRef.current.projectId === queued.projectId ? stateRef.current : queued,
    [],
  );

  /**
   * Pulls what a manager's MCP tools wrote during a turn: task plans, proposals and the workflow
   * graph. Live statuses and chat stay this browser's, so the merge keeps each side's fields.
   */
  /**
   * Takes in what the manager's MCP tools wrote on the server. `reapply` runs on the merged
   * state, for changes made here since that the server copy does not have yet.
   */
  const refreshFromServer = useCallback(
    (
      reapply?: (state: AgentsWorkspaceState) => AgentsWorkspaceState,
      scopeGroupIds?: ReadonlySet<string>,
    ) =>
      inSaveLane(async () => {
        const result = await getTeamWorkspaceRef.current({
          environmentId: input.environmentId as never,
          input: {
            projectId: input.projectId as never,
            messagesPerConversation: INITIAL_MESSAGE_PAGE,
          },
        });
        if (result._tag !== "Success" || result.value.state === null) return;
        const remote = parseWorkspaceState(result.value.state, input.projectId);
        if (remote === null) return;
        serverRevision.current = result.value.revision ?? result.value.updatedAt ?? null;
        const older = result.value.olderMessages ?? [];
        if (older.length > 0) setOlderConversations((current) => new Set([...current, ...older]));
        writeState.current((current) => {
          const merged = mergeTeamWorkspaceFromServer(
            current,
            withoutRemovedTasks(remote, removedTasks.current),
            scopeGroupIds,
          );
          return reapply === undefined ? merged : reapply(merged);
        });
      }),
    [inSaveLane, input.environmentId, input.projectId],
  );

  /** Takes the lease to settle a turn that ended, with the cards its tools made on the server. */
  const claimEndedRequest = useCallback(
    async (requestId: string): Promise<boolean> => {
      if (!(await claimGroupRequest(requestId))) return false;
      const request = stateRef.current.groupRequests?.find((entry) => entry.id === requestId);
      const group = stateRef.current.groups.find((entry) => entry.id === request?.groupId);
      if (group !== undefined && group.deputyId === request?.agentId) {
        await refreshFromServer(undefined, new Set([group.id]));
      }
      return true;
    },
    [claimGroupRequest, refreshFromServer],
  );

  const rememberRemovedTasks = useCallback(
    (before: AgentsWorkspaceState, after: Pick<AgentsWorkspaceState, "tasks">) => {
      const left = new Set(after.tasks.map((task) => task.id));
      for (const task of before.tasks) {
        if (!left.has(task.id)) removedTasks.current.set(task.id, task);
      }
    },
    [],
  );

  const readServerWorkspace = useCallback(async () => {
    const result = await getTeamWorkspaceRef.current({
      environmentId: input.environmentId as never,
      input: {
        projectId: input.projectId as never,
        messagesPerConversation: INITIAL_MESSAGE_PAGE,
      },
    });
    if (result._tag !== "Success" || result.value.state === null) return null;
    const remote = parseWorkspaceState(result.value.state, input.projectId);
    if (remote === null) return null;
    serverRevision.current = result.value.revision ?? result.value.updatedAt ?? null;
    return withoutRemovedTasks(remote, removedTasks.current);
  }, [input.environmentId, input.projectId]);

  /**
   * A stale revision means a manager tool or another tab committed first: merge onto that copy and
   * retry, several times as commits can land in a row. A save refused because a team runs drops
   * this tab's workflow edits, so later chat, results and statuses are not refused with it.
   */
  const saveWorkspaceWithRevision = useCallback(
    async (stateToSave: AgentsWorkspaceState, scopeGroupIds?: ReadonlySet<string>) => {
      const attempt = (state: AgentsWorkspaceState) =>
        saveTeamWorkspaceRef.current({
          environmentId: input.environmentId as never,
          input: {
            projectId: input.projectId as never,
            state: saveJson(state),
            ...(serverRevision.current === null
              ? {}
              : { revision: serverRevision.current as never }),
          },
        });
      let saving = stateToSave;
      let result = await attempt(saving);
      if (result._tag === "Success") {
        serverRevision.current = result.value.revision;
        return result;
      }
      for (let retry = 0; retry < SAVE_CONFLICT_RETRIES; retry += 1) {
        const failure = workspaceSaveResult(result);
        if (failure.ok || !(failure.message ?? "").includes("revision")) break;
        const remote = await readServerWorkspace();
        if (remote === null) return result;
        saving = mergeTeamWorkspaceFromServer(saving, remote, scopeGroupIds);
        writeState.current((current) =>
          mergeTeamWorkspaceFromServer(current, remote, scopeGroupIds),
        );
        result = await attempt(saving);
        if (result._tag === "Success") {
          serverRevision.current = result.value.revision;
          return result;
        }
      }
      if (!workflowLockedSave(result)) return result;
      const refused = workspaceSaveResult(result);
      const refusal = refused.ok ? null : refused.message;
      const remote = await readServerWorkspace();
      if (remote === null) return result;
      writeState.current((current) => rollbackWorkflowToServer(current, remote));
      toastManager.add({
        type: "warning",
        title: m(msg("Your workflow change was undone")),
        ...(refusal === null ? {} : { description: refusal }),
      });
      result = await attempt(rollbackWorkflowToServer(saving, remote));
      if (result._tag === "Success") serverRevision.current = result.value.revision;
      return result;
    },
    [input.environmentId, input.projectId, readServerWorkspace, saveJson],
  );
  // The server is the source of truth. A browser with no local copy opens it unchanged; a read
  // that fails or returns a document this client cannot parse never enables saving over it.
  useEffect(() => {
    if (initialLoad === null) return;
    let cancelled = false;
    void (async () => {
      const result = await getTeamWorkspaceRef.current({
        environmentId: input.environmentId as never,
        input: {
          projectId: input.projectId as never,
          messagesPerConversation: INITIAL_MESSAGE_PAGE,
        },
      });
      if (cancelled) return;
      if (result._tag === "Success") {
        serverRevision.current = result.value.revision ?? result.value.updatedAt ?? null;
      }

      let server: FirstServerRead;
      if (result._tag !== "Success") {
        server = { status: "failed" };
      } else if (result.value.state === null) {
        server = { status: "empty" };
      } else {
        const parsed = parseWorkspaceState(result.value.state, input.projectId);
        if (parsed === null) {
          server = { status: "failed" };
        } else {
          const now = Date.now();
          deleteExpiredSessions(parsed, now);
          if (stateRef.current === initialState.current) {
            capturePurgedMemberSessions(parsed, now);
          }
          server = resolveFirstServerRead(
            { status: "ok", state: purgeDeletedGroups(parsed, now) },
            initialLoad.localCopy,
            isStarterTeamWorkspace,
          );
        }
      }

      const resolved = resolveWorkspaceOnLoad(initialLoad, server);
      writeState.current((current) =>
        current === initialState.current ? resolved.state : current,
      );
      if (!resolved.savingEnabled) return;

      if (server.status === "empty") {
        // The server has no copy yet, so this install writes the first one (empty for a new
        // project). Only this project's document is written; another project's state never is.
        if (canOperate && stateRef.current.projectId === input.projectId) {
          const saved = await inSaveLane(() => saveWorkspaceWithRevision(stateRef.current));
          reportBackgroundSave(workspaceSaveResult(saved));
          if (saved._tag === "Success") localStoreRef.current.markPending(input.projectId, false);
        }
      } else if (server.status === "ok") {
        if (!initialLoad.pendingLocalEdits) {
          // These lists came from the server, so it already holds them.
          confirmedMessages.current = resolved.state.messages;
          void localStoreRef.current.save(resolved.state);
          localStoreRef.current.markPending(input.projectId, false);
        } else if (canOperate) {
          const saved = await inSaveLane(() => saveWorkspaceWithRevision(resolved.state));
          reportBackgroundSave(workspaceSaveResult(saved));
          if (saved._tag === "Success") localStoreRef.current.markPending(input.projectId, false);
        }
        if (result._tag === "Success") {
          setOlderConversations(new Set(result.value.olderMessages ?? []));
        }
      }
      setServerReady(true);
    })();
    return () => {
      cancelled = true;
    };
  }, [
    canOperate,
    capturePurgedMemberSessions,
    deleteExpiredSessions,
    inSaveLane,
    initialLoad,
    input.environmentId,
    input.projectId,
    reportBackgroundSave,
    saveWorkspaceWithRevision,
  ]);

  // Persist after edits settle so progress ticks do not write on every frame. Every save goes
  // through, even while members work for an hour: skipping them lost a whole run when the app
  // reloaded. While a manager's turn runs, its MCP tools write the same document, so the save
  // merges with the server's copy first instead of overwriting it.
  const persistWorkspace = useCallback(() => {
    const pending = stateRef.current;
    if (pending.projectId !== input.projectId) return;
    void localStoreRef.current.save(pending);
    localStoreRef.current.markPending(input.projectId, true);
    saveGeneration.current += 1;
    const generation = saveGeneration.current;
    void inSaveLane(async () => {
      // A newer save waits behind this one and carries these changes too.
      if (generation !== saveGeneration.current) return;
      const snapshot = latestForProject(pending);
      let toSave = snapshot;
      const runningTeams = managerTurnGroupIds(snapshot);
      if (runningTeams.size > 0) {
        const remote = await readServerWorkspace();
        if (remote !== null) {
          toSave = mergeTeamWorkspaceFromServer(snapshot, remote, runningTeams);
          writeState.current((current) =>
            mergeTeamWorkspaceFromServer(current, remote, runningTeams),
          );
        }
      }
      const result = await saveWorkspaceWithRevision(toSave, runningTeams);
      reportBackgroundSave(workspaceSaveResult(result));
      if (result._tag !== "Success") return;
      confirmedMessages.current = toSave.messages;
      if (generation !== saveGeneration.current) return;
      localStoreRef.current.markPending(input.projectId, false);
      // The server now holds this history, so closed, idle conversations keep only their last page.
      const latest = stateRef.current;
      const keep = new Set(busyConversationIds(latest));
      if (openConversationRef.current !== null) keep.add(openConversationRef.current);
      const { state: trimmed, trimmed: conversations } = trimToHotWindow(latest, toSave, keep);
      if (trimmed === latest) return;
      stateRef.current = trimmed;
      writeState.current((current) => (current === latest ? trimmed : current));
      setOlderConversations((current) => new Set([...current, ...conversations]));
    });
  }, [
    inSaveLane,
    input.projectId,
    latestForProject,
    readServerWorkspace,
    reportBackgroundSave,
    saveWorkspaceWithRevision,
  ]);

  // Debounced with a max wait, so a run that keeps changing state still saves at a bounded rate,
  // and a pending save is flushed when the page is hidden or the workspace unmounts.
  useEffect(() => {
    const scheduler = createWorkspaceSaveScheduler(persistWorkspace);
    saveSchedulerRef.current = scheduler;
    const onPageHide = () => scheduler.flush();
    window.addEventListener("pagehide", onPageHide);
    return () => {
      window.removeEventListener("pagehide", onPageHide);
      scheduler.flush();
      scheduler.dispose();
      saveSchedulerRef.current = null;
    };
  }, [persistWorkspace]);

  useEffect(() => {
    if (!serverReady || !canOperate) return;
    // A document belongs to the project it was loaded for; never save it under another id.
    if (state.projectId !== input.projectId) return;
    saveSchedulerRef.current?.schedule();
    // A member's work ending is saved at once: the manager woken by its reply hands it the next
    // task, and the server must not still see it busy.
    const out = workOutIds(state);
    if (workSettled(workOutRef.current, out)) saveSchedulerRef.current?.flush();
    workOutRef.current = out;
  }, [canOperate, input.projectId, serverReady, state]);

  const active = hasActiveAgents(state);
  const simulated = hasSimulatedWork(state);
  useEffect(() => {
    if (!simulated) return;
    const interval = setInterval(
      () =>
        writeState.current((current) =>
          finalizeGroupRequests(orchestrationTick(current), { at: nowIso(), newId }),
        ),
      550,
    );
    return () => clearInterval(interval);
  }, [simulated]);

  // Keep this tab's lease on the requests it is running. If the tab closes, the lease expires and
  // another client showing the same team can take the request over and settle it once.
  const runningRequestIds = useMemo(
    () =>
      (state.groupRequests ?? [])
        .filter((request) => request.status === "running")
        .map((request) => request.id)
        .join("|"),
    [state.groupRequests],
  );
  useEffect(() => {
    if (runningRequestIds === "") return;
    const ids = runningRequestIds.split("|");
    const renew = () => {
      for (const id of ids) void claimGroupRequest(id, REQUEST_LEASE_MS);
    };
    renew();
    const interval = setInterval(renew, REQUEST_LEASE_RENEW_MS);
    return () => clearInterval(interval);
  }, [claimGroupRequest, runningRequestIds]);

  // A purge removes agents, so selection is projected onto the agents that still exist.
  const selectedAgentIds = useMemo(() => {
    const ids = new Set(state.agents.map((agent) => agent.id));
    return new Set([...selectedIds].filter((id) => ids.has(id)));
  }, [selectedIds, state.agents]);
  const resolvedActiveAgentId =
    activeAgentId !== null && state.agents.some((agent) => agent.id === activeAgentId)
      ? activeAgentId
      : null;
  const activeAgent = useMemo(
    () => state.agents.find((agent) => agent.id === resolvedActiveAgentId) ?? null,
    [resolvedActiveAgentId, state.agents],
  );
  const stats = useMemo(() => workspaceStats(state), [state]);

  const saveNow = useCallback(async (): Promise<WorkspaceSaveResult> => {
    if (!canOperate) {
      setSaveError(null);
      return { ok: false, message: null };
    }
    void localStoreRef.current.save(stateRef.current);
    localStoreRef.current.markPending(input.projectId, true);
    let saved = stateRef.current;
    const result = await inSaveLane(() => {
      saved = latestForProject(saved);
      return saveWorkspaceWithRevision(saved);
    });
    if (result._tag === "Success") {
      confirmedMessages.current = saved.messages;
      localStoreRef.current.markPending(input.projectId, false);
    }
    const outcome = workspaceSaveResult(result);
    setSaveError(outcome.ok ? null : (outcome.message ?? ""));
    return outcome;
  }, [canOperate, inSaveLane, input.projectId, latestForProject, saveWorkspaceWithRevision]);

  const updateAgent = useCallback((id: string, patch: Partial<WorkspaceAgent>) => {
    const current = stateRef.current;
    // A model change rides the same idle lock as the session picker, so no caller can swap the
    // model of an agent that started working; patches that keep the model, and unrelated fields
    // such as x/y, favorite or workflow, go through as before.
    if (
      patch.model !== undefined &&
      patch.model !== current.agents.find((candidate) => candidate.id === id)?.model
    ) {
      const agent = current.agents.find((candidate) => candidate.id === id);
      if (agent === undefined || !canChangeAgentModel(agent, current.tasks)) return current;
    }
    const next = updateAgentInWorkspace(current, id, patch);
    if (next === current) return next;
    stateRef.current = next;
    writeState.current(next);
    // A resumed agent reads what waited for it and takes the next queued task now, not at the
    // team's next event. Resume lets a team held since the app started go too.
    const before = current.agents.find((candidate) => candidate.id === id);
    if (patch.pausedByUser === false && before?.pausedByUser === true && before.groupId !== null) {
      readWaitingTurnsRef.current(before.groupId, id);
      releaseTeamRef.current(before.groupId);
      dispatchQueueRef.current(before.groupId);
      wakeIdleManagerRef.current(before.groupId, true);
    }
    return next;
  }, []);

  /**
   * Changes one agent's model from its session. The idle lock lives in the shared mutation, not
   * in the picker: a picker left open while the agent starts working comes back refused, and the
   * agent keeps the model it is running on.
   */
  const updateAgentModel = useCallback((id: string, model: string): AgentModelChange => {
    const current = stateRef.current;
    const { state: next, change } = updateAgentModelInWorkspace(current, id, model);
    if (next !== current) {
      stateRef.current = next;
      writeState.current(next);
    }
    return change;
  }, []);

  const addAgent = useCallback(
    async (agent: WorkspaceAgent): Promise<WorkspaceSaveResult> => {
      if (!canOperate) return { ok: false, message: null };
      const current = stateRef.current;
      const next = addAgentToWorkspace(current, agent);
      if (next !== current) {
        stateRef.current = next;
        writeState.current(next);
        setSelectedIds(new Set([agent.id]));
        setActiveAgentId(agent.id);
        void localStoreRef.current.save(next);
      }
      localStoreRef.current.markPending(input.projectId, true);
      let saved = next;
      const result = await inSaveLane(() => {
        saved = latestForProject(saved);
        return saveWorkspaceWithRevision(saved);
      });
      if (result._tag === "Success") {
        confirmedMessages.current = saved.messages;
        localStoreRef.current.markPending(input.projectId, false);
      }
      const outcome = workspaceSaveResult(result);
      setSaveError(outcome.ok ? null : (outcome.message ?? ""));
      return outcome;
    },
    [canOperate, inSaveLane, input.projectId, latestForProject, saveWorkspaceWithRevision],
  );

  const removeAgents = useCallback((ids: ReadonlyArray<string>) => {
    const removable = ids.filter((id) =>
      stateRef.current.agents.some((agent) => agent.id === id && agent.groupId === null),
    );
    if (removable.length === 0) return;
    const removed = new Set(removable);
    const next = addTombstones(removeAgentsFromWorkspace(stateRef.current, removable), {
      agents: removable,
    });
    stateRef.current = next;
    writeState.current(next);
    setSelectedIds(new Set());
    setActiveAgentId((current) => (current !== null && removed.has(current) ? null : current));
  }, []);

  /**
   * Kicks one member out of its team. The agent survives as a standalone agent; the shared
   * mutation refuses a busy team or a leader/deputy, so the menu is not the only guard.
   */
  /** Deletes threads for good, here and in their provider's own history. */
  const deleteThreadsWithHistory = useCallback(
    (threadIds: ReadonlyArray<string>) => {
      for (const threadId of threadIds) {
        void deleteThreadRef.current({
          environmentId: input.environmentId as never,
          input: { threadId: threadId as never, deleteProviderHistory: true },
        });
      }
    },
    [input.environmentId],
  );

  const removeAgentFromTeam = useCallback((agentId: string) => {
    writeState.current((current) => removeAgentFromTeamInState(current, agentId).state);
    setSelectedIds((current) => {
      if (!current.has(agentId)) return current;
      const next = new Set(current);
      next.delete(agentId);
      return next;
    });
    setActiveAgentId((current) => (current === agentId ? null : current));
  }, []);

  const duplicateAgents = useCallback((ids: ReadonlyArray<string>) => {
    writeState.current((current) => {
      const source = current.agents.filter((agent) => ids.includes(agent.id));
      const copies = source.map((agent) => duplicateAgent(agent));
      return { ...current, agents: [...current.agents, ...copies], updatedAt: nowIso() };
    });
  }, []);

  const addEdge = useCallback(
    (
      source: string,
      target: string,
      kind: EdgeKind = "delegation",
      condition: EdgeCondition = "always",
    ) => {
      writeState.current((current) =>
        addWorkflowEdgeToState(current, { source, target, kind, condition }),
      );
    },
    [],
  );

  const updateEdge = useCallback((id: string, patch: Partial<WorkspaceEdge>) => {
    writeState.current((current) => updateWorkflowEdgeInState(current, id, patch));
  }, []);

  const removeEdge = useCallback((id: string) => {
    writeState.current((current) => {
      const next = removeWorkflowEdgeFromState(current, id);
      return next === current ? current : addTombstones(next, { edges: [id] });
    });
  }, []);

  const groupAgents = useCallback(
    (ids: ReadonlyArray<string>, name: string, color: string) => {
      const group: WorkspaceGroup = { id: newId(), name, color, collapsed: false };
      // A team made in this app session has nothing left from before to hold.
      teamStartupHold.release(holdScope, group.id);
      writeState.current((current) =>
        enforceTeamManagers({
          ...current,
          groups: [...current.groups, group],
          agents: current.agents.map((agent) =>
            ids.includes(agent.id) ? { ...agent, groupId: group.id } : agent,
          ),
          updatedAt: nowIso(),
        }),
      );
    },
    [holdScope],
  );

  /**
   * Soft-deletes the team; its members stay attached until the undo window ends. With
   * `deleteSessions`, the purge also deletes its members' session threads.
   */
  const removeGroup = useCallback((id: string, deleteSessions = false) => {
    writeState.current((current) => softDeleteGroup(current, id, Date.now(), deleteSessions));
  }, []);

  const undoRemoveGroup = useCallback((id: string): { readonly renamedTo: string | null } => {
    let renamedTo: string | null = null;
    writeState.current((current) => {
      const restored = restoreGroupWithFreeName(current, id);
      renamedTo = restored.renamedTo;
      return restored.state;
    });
    return { renamedTo };
  }, []);

  // The soft-delete view expects the reversible names.
  const deleteGroup = removeGroup;
  const undoDeleteGroup = undoRemoveGroup;

  // Purge expired teams the moment the countdown ends while the workspace is open.
  useEffect(() => {
    const deadlines = state.groups
      .filter((group) => group.deletedAt !== undefined)
      .map((group) => Date.parse(group.deletedAt!))
      .filter((value) => Number.isFinite(value))
      .map((value) => value + DELETED_TEAM_TTL_MS);
    if (deadlines.length === 0) return;
    const timer = setTimeout(
      () => {
        const now = Date.now();
        deleteExpiredSessions(stateRef.current, now);
        capturePurgedMemberSessions(stateRef.current, now);
        writeState.current((current) => purgeDeletedGroups(current, now));
      },
      Math.max(0, Math.min(...deadlines) - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [capturePurgedMemberSessions, deleteExpiredSessions, state.groups]);

  const setViewport = useCallback((viewport: WorkspaceViewport) => {
    writeState.current((current) => ({ ...current, viewport }));
  }, []);

  const toggleSelected = useCallback((id: string, additive: boolean) => {
    setSelectedIds((current) => {
      if (!additive) return new Set([id]);
      const next = new Set(current);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
    setActiveAgentId(id);
  }, []);

  const selectOnly = useCallback((id: string | null) => {
    setSelectedIds(id === null ? new Set() : new Set([id]));
    setActiveAgentId(id);
  }, []);

  /** Selects every live agent, or only the given ids (a workflow scoped to one team). */
  const selectAll = useCallback(
    (ids?: ReadonlyArray<string>) => {
      const allowed = ids === undefined ? null : new Set(ids);
      setSelectedIds(
        new Set(
          state.agents
            .filter(
              (agent) =>
                !isAgentInDeletedGroup(state, agent) && (allowed === null || allowed.has(agent.id)),
            )
            .map((agent) => agent.id),
        ),
      );
    },
    [state],
  );

  const addMessage = useCallback(
    (agentId: string, text: string, role: "user" | "agent" | "system") => {
      writeState.current((current) => ({
        ...current,
        messages: {
          ...current.messages,
          [agentId]: [
            ...(current.messages[agentId] ?? []),
            { id: newId(), role, text, at: nowIso() },
          ],
        },
        updatedAt: nowIso(),
      }));
    },
    [],
  );

  const addConversationMessage = useCallback(
    (conversationId: string, message: Omit<WorkspaceMessage, "id" | "at">) => {
      writeState.current((current) => {
        // An agent may only message an agent it is linked to; other agent-to-agent chatter is
        // dropped so a group chat stays the conversations the workflow defines.
        if (
          message.role === "agent" &&
          message.senderId != null &&
          message.recipientId != null &&
          !canAgentMessage(message.senderId, message.recipientId, current.agents, current.edges)
        ) {
          return current;
        }
        return {
          ...current,
          messages: {
            ...current.messages,
            [conversationId]: [
              ...(current.messages[conversationId] ?? []),
              { ...message, id: newId(), at: nowIso() },
            ],
          },
          updatedAt: nowIso(),
        };
      });
    },
    [],
  );

  /** Requests whose turn delivery (including git worktree setup) is currently in flight. */
  const deliveringRequestsRef = useRef(new Set<string>());
  const isDeliveringRequest = useCallback(
    (requestId: string) => deliveringRequestsRef.current.has(requestId),
    [],
  );

  /**
   * Starts one turn of a group request in the member's harness session (created on its first
   * turn). Only the session's final answer returns to the group, via settleGroupSessionRequest.
   */
  const deliverGroupTurnCore = useCallback(
    async (input: {
      requestId: string;
      agent: WorkspaceAgent;
      /** The team this turn belongs to; null for a standalone agent's own chat. */
      group: WorkspaceGroup | null;
      threadId: string;
      firstTurn: boolean;
      turnMessageId: string;
      /** The message itself; the team context is added in front when the session needs it. */
      text: string;
      heading: string | undefined;
      /** Replies that came in since the agent's last turn (repliesBlock), read before the message. */
      replies?: string;
      at: string;
      /** Sent exactly as written, without the team context (a `/compact` command). */
      raw?: boolean;
      /** A new session that carries on in the old session's worktree. */
      worktree?: { readonly path: string; readonly branch: string | null };
      /** A short recap when a provider switch moved the agent to a fresh session. */
      carryover?: string;
      /** The session was compacted: send the member's identity and team rules again. */
      reintroduce?: boolean;
    }) => {
      const { group, threadId, firstTurn, turnMessageId, at } = input;
      let { agent } = input;
      const fail = (reason: string) =>
        settleGroupSessionRequestRef.current(input.requestId, { succeeded: false, text: reason });
      const model = agent.model.trim();
      if (agent.providerInstanceId.trim() === "" || model === "") {
        fail(`${agent.name} has no harness or model selected, so it could not run this request.`);
        return;
      }
      const effortOptions = agentEffortSelection(hookInput.providers ?? [], agent);
      const modelSelection = {
        instanceId: agent.providerInstanceId,
        model,
        ...(effortOptions === undefined ? {} : { options: effortOptions }),
      } as never;
      const environmentId = hookInput.environmentId as never;
      const self = () =>
        stateRef.current.agents.find((candidate) => candidate.id === agent.id) ?? agent;
      const request = stateRef.current.groupRequests?.find(
        (candidate) => candidate.id === input.requestId,
      );
      const ownWorktree =
        group !== null &&
        hookInput.isGitRepo === true &&
        needsOwnWorktree(
          stateRef.current,
          group,
          agent.id,
          stateRef.current.tasks.find((task) => task.id === request?.handoffTaskId),
        );
      // A member's session changes folder only between tasks, never under work in progress.
      const kept = self().keptWorktree;
      const placesMember =
        !firstTurn &&
        group !== null &&
        hookInput.isGitRepo === true &&
        input.worktree === undefined &&
        agent.id !== group.leaderId &&
        agent.id !== group.deputyId &&
        (kept?.finished ?? memberTaskSettled(stateRef.current, { agentId: agent.id }));
      const shell = threadShellsRef.current.find(
        (candidate) =>
          candidate.environmentId === hookInput.environmentId && candidate.id === threadId,
      );
      // While the thread list loads, the worktree it keeps is where its session runs.
      const sessionPath = shell === undefined ? (kept?.path ?? null) : (shell.worktreePath ?? null);
      const inProjectFolder =
        sessionPath === null || samePath(sessionPath, hookInput.workspaceRoot);
      // A member keeps one worktree across tasks: a new task starts a new branch in it.
      const reusePath =
        ownWorktree && input.worktree === undefined
          ? worktreeToReuse(self(), firstTurn)
          : undefined;
      const reused =
        reusePath === undefined ? null : await startBranchInKeptWorktree(agent.id, reusePath);
      if (firstTurn && reused === "dirty") {
        // Its uncommitted work stays there; the new session gets a worktree of its own.
        stateRef.current = withKeptWorktree(stateRef.current, agent.id, null);
        writeState.current((current) => withKeptWorktree(current, agent.id, null));
      }
      const carriedWorktree =
        input.worktree ?? (firstTurn && reused !== null && reused !== "dirty" ? reused : undefined);
      // A new session gets a worktree of its own (or the one it carries on in).
      if (
        firstTurn &&
        stateRef.current.agents.find((candidate) => candidate.id === agent.id)?.worktreeRemoved ===
          true
      ) {
        markWorktreeRemoved(agent.id, false);
      }
      let newWorktree:
        | {
            path: string;
            branch: string;
            previousBranch: string | null;
            fromSharedFolder?: boolean;
          }
        | undefined;
      if (!firstTurn && reused !== null && reused !== "dirty") {
        await updateThreadMetadata({
          environmentId: hookInput.environmentId as never,
          input: { threadId: threadId as never, worktreePath: reused.path, branch: reused.branch },
        });
        newWorktree = { ...reused, ...(inProjectFolder ? { fromSharedFolder: true } : {}) };
      }
      const fromSharedFolder = placesMember && ownWorktree && reused === null && inProjectFolder;
      if (!firstTurn && ownWorktree && (self().worktreeRemoved === true || fromSharedFolder)) {
        const created = await createWorktreeRef.current({
          environmentId: hookInput.environmentId as never,
          input: {
            cwd: hookInput.workspaceRoot,
            refName: "HEAD",
            newRefName: buildTemporaryWorktreeBranchName(randomHex),
            path: null,
          },
        });
        const bound =
          created._tag === "Success"
            ? await updateThreadMetadata({
                environmentId: hookInput.environmentId as never,
                input: {
                  threadId: threadId as never,
                  worktreePath: created.value.worktree.path,
                  branch: created.value.worktree.refName,
                },
              })
            : null;
        if (created._tag !== "Success" || bound?._tag !== "Success") {
          fail(
            `${agent.name} needs a fresh git worktree for this request, but it could not be made.`,
          );
          return;
        }
        newWorktree = {
          path: created.value.worktree.path,
          branch: created.value.worktree.refName,
          previousBranch: null,
          ...(fromSharedFolder ? { fromSharedFolder: true } : {}),
        };
        markWorktreeRemoved(agent.id, false);
      }
      // A task that needs no worktree stays in the one the member has, but one that is gone would
      // be checked out again when the turn starts: the member moves to the project folder instead.
      let movedToSharedFolder: string | undefined;
      if (placesMember && !ownWorktree && !inProjectFolder && sessionPath !== null) {
        const status = await readStatusRef.current({ environmentId, input: { cwd: sessionPath } });
        if (status._tag === "Success" && !status.value.isRepo) {
          const moved = await updateThreadMetadata({
            environmentId,
            input: { threadId: threadId as never, worktreePath: null, branch: null },
          });
          if (moved._tag !== "Success") {
            fail(
              `${agent.name}'s worktree is gone, and its session could not move to the project folder.`,
            );
            return;
          }
          stateRef.current = withKeptWorktree(stateRef.current, agent.id, null);
          writeState.current((current) => withKeptWorktree(current, agent.id, null));
          movedToSharedFolder = hookInput.workspaceRoot;
        }
      }
      if (group === null && agent.profileId === undefined && input.raw !== true) {
        // A lone agent starts its work sessions as its profile, so its chat needs one first.
        const created = await createAgentProfileRef.current({
          environmentId,
          input: workspaceAgentProfileFields(agent),
        });
        if (created._tag === "Success") {
          const profileId = created.value.profile.id;
          agent = { ...agent, profileId };
          const linked = (latest: AgentsWorkspaceState) => ({
            ...latest,
            agents: latest.agents.map((candidate) =>
              candidate.id === agent.id ? { ...candidate, profileId } : candidate,
            ),
          });
          stateRef.current = linked(stateRef.current);
          writeState.current(linked);
        }
      }
      const current = stateRef.current;
      const members =
        group === null
          ? []
          : current.agents.filter(
              (candidate) => candidate.groupId === group.id && candidate.id !== agent.id,
            );
      const teamIds = new Set([agent.id, ...members.map((member) => member.id)]);
      // A new session gets its own worktree, branched from what the project folder has checked out.
      const inWorktree = firstTurn && carriedWorktree === undefined && ownWorktree;
      const isMember = group !== null && agent.id !== group.leaderId && agent.id !== group.deputyId;
      const title = group === null ? agent.name : `${group.name} · ${agent.name}`;
      let turnText: string;
      let rosterKey: string | undefined;
      if (input.raw === true) {
        turnText = input.replies ? `${input.replies}\n\n${input.text}` : input.text;
      } else if (group === null) {
        const turn = standaloneTurnText({
          agent,
          text: input.text,
          firstTurn,
          heading: input.heading,
          carryover: input.carryover,
          replies: input.replies,
          previousGuideKey: agent.sessionRosterKey,
        });
        turnText = turn.text;
        rosterKey = turn.guideKey;
      } else {
        const turn = sessionTurnText({
          agent,
          group,
          members,
          edges: current.edges,
          tasks: current.tasks.filter((task) => teamIds.has(task.agentId)),
          stoppedTaskIds: stoppedTaskIds(current),
          text: input.text,
          firstTurn,
          previousRosterKey: agent.sessionRosterKey,
          heading: input.heading,
          worktreeOf:
            inWorktree || carriedWorktree !== undefined ? hookInput.workspaceRoot : undefined,
          sharedFolder:
            firstTurn &&
            isMember &&
            hookInput.isGitRepo === true &&
            !inWorktree &&
            carriedWorktree === undefined
              ? hookInput.workspaceRoot
              : undefined,
          gitProject: hookInput.isGitRepo === true,
          newWorktree,
          movedToSharedFolder,
          carryover: input.carryover,
          reintroduce: input.reintroduce,
          replies: input.replies,
        });
        turnText = turn.text;
        rosterKey = turn.rosterKey;
      }
      // Stop can arrive while the turn's worktree is released or made, before there is any run
      // to interrupt: the request must not start then.
      const prepared = preparedTurn(stateRef.current, input.requestId);
      if (prepared.kind !== "start") {
        if (prepared.kind === "stop") {
          writeState.current((latest) =>
            settleGroupRequest(latest, {
              requestId: input.requestId,
              succeeded: false,
              text: msg("Stopped before it started."),
              status: "interrupted",
              at: nowIso(),
              newId,
            }),
          );
        }
        if (firstTurn) {
          // Its session was never created, so the link must not be kept: the next request
          // makes a fresh one instead of starting a turn on a thread that is not there.
          writeState.current((latest) => ({
            ...latest,
            agents: latest.agents.map((candidate) =>
              candidate.id === agent.id && candidate.threadId === threadId
                ? withoutThread(candidate)
                : candidate,
            ),
          }));
        }
        return;
      }
      const dispatched = markRequestDispatched(stateRef.current, input.requestId, nowIso());
      if (dispatched !== stateRef.current) {
        stateRef.current = dispatched;
        writeState.current(dispatched);
      }
      const resolvedMode = resolveExecutionMode(agent, group);
      if (firstTurn && group !== null) {
        // The server gives a session its team tools only once the saved team names its thread.
        // Unsaved, a new session (a recovery's fresh one, say) starts without the team tools.
        await saveNow().catch(() => undefined);
      }
      const result = await startThreadTurnRef.current({
        environmentId: hookInput.environmentId as never,
        input: {
          threadId: threadId as never,
          message: {
            messageId: turnMessageId as never,
            role: "user",
            text: turnText,
            attachments: [],
          },
          modelSelection,
          runtimeMode: runtimeModeForExecutionMode(resolvedMode),
          interactionMode: DEFAULT_INTERACTION_MODE,
          ...(firstTurn
            ? {
                titleSeed: title,
                bootstrap: {
                  createThread: {
                    projectId: hookInput.projectId as never,
                    title,
                    modelSelection,
                    runtimeMode: runtimeModeForExecutionMode(resolvedMode),
                    interactionMode: DEFAULT_INTERACTION_MODE,
                    branch: carriedWorktree?.branch ?? null,
                    worktreePath: carriedWorktree?.path ?? null,
                    createdAt: at,
                    ...(agent.profileId === undefined
                      ? {}
                      : { agentProfileId: agent.profileId as never }),
                  },
                  ...(inWorktree
                    ? {
                        prepareWorktree: {
                          projectCwd: hookInput.workspaceRoot,
                          baseBranch: "HEAD",
                          requireWorktree: true,
                        },
                        runSetupScript: true,
                      }
                    : {}),
                },
              }
            : {}),
          createdAt: at,
        },
      });
      if (result._tag === "Success" && firstTurn) {
        // Tagged as soon as it exists, so it stays a team session even if this browser's link to
        // it is lost before the workspace tags it.
        void setThreadTagRef.current({
          environmentId: hookInput.environmentId as never,
          input: { threadId: threadId as never, tag: TEAM_SESSION_THREAD_TAG, tagged: true },
        });
      }
      if (result._tag === "Success" && rosterKey !== undefined) {
        // The session now knows this team; later turns resend it only when it changes.
        writeState.current((latest) => ({
          ...latest,
          agents: latest.agents.map((candidate) =>
            candidate.id === agent.id ? { ...candidate, sessionRosterKey: rosterKey } : candidate,
          ),
        }));
      }
      if (result._tag === "Failure") {
        if (firstTurn) {
          // The session was never created; the next request should try a fresh one.
          writeState.current((latest) => ({
            ...latest,
            agents: latest.agents.map((candidate) =>
              candidate.id === agent.id && candidate.threadId === threadId
                ? withoutThread(candidate)
                : candidate,
            ),
          }));
        }
        fail(
          `Could not start ${agent.name}'s session: ${String(squashAtomCommandFailure(result))}`,
        );
      }
    },
    [
      hookInput.environmentId,
      hookInput.projectId,
      hookInput.workspaceRoot,
      hookInput.isGitRepo,
      hookInput.providers,
      markWorktreeRemoved,
      saveNow,
      startBranchInKeptWorktree,
      updateThreadMetadata,
    ],
  );

  const deliverGroupTurn = useCallback(
    (input: Parameters<typeof deliverGroupTurnCore>[0]) => {
      deliveringRequestsRef.current.add(input.requestId);
      return deliverGroupTurnCore(input).finally(() => {
        deliveringRequestsRef.current.delete(input.requestId);
      });
    },
    [deliverGroupTurnCore],
  );

  /** Take-over turns for a busy or paused agent, per team and agent (see mergeDeferredTurns). */
  const deferredTurns = useRef(new Map<string, ReadonlyArray<DeferredTurn>>());
  /** Which agents have one: they live only here, so the team runtime stays mounted for them. */
  const [deferredKeys, setDeferredKeys] = useState<ReadonlySet<string>>(new Set());
  const keepDeferredTurns = useCallback((key: string, turns: ReadonlyArray<DeferredTurn>) => {
    if (turns.length === 0) deferredTurns.current.delete(key);
    else deferredTurns.current.set(key, turns);
    setDeferredKeys(new Set(deferredTurns.current.keys()));
  }, []);
  /** Members whose request is being claimed: not running yet, but not free for queued work. */
  const startingMembers = useRef(new Set<string>());

  /** Sends one group request to one member's harness session (see deliverGroupTurn). */
  const sendGroupRequest = useCallback(
    async (input: {
      groupId: string;
      agentId: string;
      text: string;
      handoff?: { readonly fromAgentId: string; readonly taskId: string };
      /** Hand-offs between the user's message and this request. */
      depth?: number;
      /** The manager's @mention started it (see WorkspaceGroupRequest.answersManager). */
      answersManager?: boolean;
      /** Keeps the opening message in the session (results routed back to an agent). */
      hidden?: boolean;
      /** Waiting messages this request sends together; the last one's id is the request's. */
      batchedMessageIds?: ReadonlyArray<string>;
      /** The hand-off a report-back turn answers (see reportBackTurn). */
      continuesTaskId?: string;
      /** A take-over turn: it must hand the stopped work on, not finish it itself. */
      takeover?: boolean;
      /** A wake while members still work (see statusWake). */
      statusWake?: boolean;
      /** The failed task this request takes over, so its completion counts for the original. */
      supersedesTaskId?: string;
      /** A failed request to run again with the same words and task. */
      retriesRequestId?: string;
      /** Tasks whose results this turn reports, so a final summary is not repeated. */
      reportsTaskIds?: ReadonlyArray<string> | undefined;
      /** A fixed id, for a turn that may start only once whichever tab asks (see idleManagerTurn). */
      requestId?: string;
    }): Promise<boolean> => {
      const requestId = input.requestId ?? input.batchedMessageIds?.at(-1) ?? newId();
      startingMembers.current.add(input.agentId);
      // One client runs each request. If another tab holds the lease, it already dispatched it.
      // Claimed before reading state: a manager's hand-offs are sent together, and a snapshot read
      // before this wait would overwrite the requests the others started meanwhile. Tried twice,
      // since many hand-offs claim at once and one failed call must not drop a task.
      const claimed = (await claimGroupRequest(requestId)) || (await claimGroupRequest(requestId));
      startingMembers.current.delete(input.agentId);
      if (!claimed) return false;
      const at = nowIso();
      const current = stateRef.current;
      const retried =
        input.retriesRequestId === undefined
          ? undefined
          : (current.groupRequests ?? []).find(
              (request) =>
                request.id === input.retriesRequestId &&
                request.agentId === input.agentId &&
                request.groupId === input.groupId &&
                request.status === "failed",
            );
      if (input.retriesRequestId !== undefined && retried === undefined) return false;
      // The user writing to a member whose hand-off failed puts it back on that task.
      const automated =
        input.hidden === true ||
        input.handoff !== undefined ||
        input.continuesTaskId !== undefined ||
        input.supersedesTaskId !== undefined ||
        retried !== undefined;
      const resumes = automated ? null : resumableTask(current, input.agentId, input.text);
      const resumesTaskId = retried?.handoffTaskId ?? resumes?.id;
      if (resumesTaskId !== undefined) {
        // A take-over still held for this task would give the same work to someone else.
        for (const [key, held] of deferredTurns.current) {
          const others = held.filter((turn) => turn.supersedesTaskId !== resumesTaskId);
          if (others.length !== held.length) keepDeferredTurns(key, others);
        }
      }
      const agent = current.agents.find((candidate) => candidate.id === input.agentId);
      const group = current.groups.find((candidate) => candidate.id === input.groupId) ?? null;
      // A standalone agent's conversation is keyed by its own id and has no team.
      const standalone =
        agent !== undefined && agent.groupId === null && input.groupId === agent.id;
      if (agent === undefined || (!standalone && group === null)) return false;
      // A provider switch cannot continue the same harness session: retire it and start fresh.
      const providerSwitched = providerChangedForSession(agent);
      // A member's new task starts a new session, so its context does not pile up across tasks.
      const newTaskSession =
        providerSwitched ||
        (input.handoff !== undefined &&
          agent.threadId !== undefined &&
          group !== null &&
          agent.id !== group.leaderId &&
          agent.id !== group.deputyId &&
          managerSettings(group).newSessionPerTask);
      const firstTurn = agent.threadId === undefined || newTaskSession;
      const threadId = newTaskSession ? newThreadId() : (agent.threadId ?? newThreadId());
      const turnMessageId = newMessageId();
      const carryover = providerSwitched
        ? providerSwitchSummary({ agent, messages: current.messages[input.groupId] ?? [] })
        : undefined;
      const next = startGroupRequest(current, {
        ...input,
        ...(resumesTaskId === undefined ? {} : { resumesTaskId }),
        ...(newTaskSession ? { newSession: true } : {}),
        requestId,
        at,
        threadId,
        turnMessageId,
      });
      if (next === current) return false;
      stateRef.current = next;
      writeState.current(next);
      const turnAgent = newTaskSession
        ? (next.agents.find((candidate) => candidate.id === agent.id) ?? agent)
        : agent;

      // The chat message this turn answers, shown to the agent by its short id.
      const openingMessageId = (next.groupRequests ?? []).find(
        (candidate) => candidate.id === requestId,
      )?.messageId;
      const handedOutBy =
        input.handoff === undefined
          ? undefined
          : current.agents.find((candidate) => candidate.id === input.handoff?.fromAgentId);
      await deliverGroupTurn({
        requestId,
        agent: turnAgent,
        group,
        threadId,
        firstTurn,
        turnMessageId,
        text:
          handedOutBy === undefined
            ? input.text
            : handoffTurnText(
                handedOutBy.name,
                input.text,
                handedOutBy.id === group?.deputyId,
                chainAbove(next, input.handoff?.taskId)
                  .filter((member) => member.id !== handedOutBy.id)
                  .map((member) => member.name),
                openingMessageId,
                nextStepMembers(next, agent.id, [
                  handedOutBy.id,
                  ...chainAbove(next, input.handoff?.taskId).map((member) => member.id),
                ]).map((member) => member.name),
              ),
        // The replies come first; the message keeps its own label after them.
        replies: repliesBlock(agent.pendingReplies),
        // Say who is talking: a member's session must not take a hand-off for the user's words.
        heading: turnHeading({
          fromName: handedOutBy?.name,
          hidden: input.hidden === true,
          ...(input.hidden === true || openingMessageId === undefined
            ? {}
            : { messageId: openingMessageId }),
        }),
        at,
        ...(carryover === undefined ? {} : { carryover }),
      });
      return true;
    },
    [claimGroupRequest, deliverGroupTurn, keepDeferredTurns],
  );

  /**
   * Hands work that ended before it was finished (out of quota, cancelled, never started, lost),
   * with what was done so far, to whoever asked for it, or the manager, to pass on.
   */
  const passOnStoppedWork = useCallback(
    (
      request: Pick<
        WorkspaceGroupRequest,
        "groupId" | "agentId" | "handoffTaskId" | "stopRequested" | "depth" | "text"
      >,
      end: {
        readonly workSoFar: string;
        readonly failure?: RunFailure | undefined;
        /** What happened, for a run that never started or was lost. */
        readonly happened?: string | undefined;
      },
    ) => {
      const { groupId } = request;
      const current = stateRef.current;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      const taker = group === undefined ? null : stoppedWorkTakenBy(current, group, request, false);
      if (taker === null) return;
      const stopped = current.agents.find((agent) => agent.id === request.agentId);
      const task = current.tasks.find((candidate) => candidate.id === request.handoffTaskId);
      // Link the taker's task to the one that stopped, so finishing it marks the original done.
      const failedTask =
        task ??
        current.tasks.findLast(
          (candidate) => candidate.agentId === request.agentId && candidate.status === "failed",
        );
      const takeover: DeferredTurn = {
        groupId,
        agentId: taker.id,
        text: takeoverTurnText({
          stoppedName: stopped?.name ?? "",
          task: task?.title ?? request.text,
          workSoFar: end.workSoFar,
          // Free means no work out, not an "idle" status: a member whose run failed or finished
          // is free too.
          freeNames: freeMemberNames(current, groupId, [taker.id, stopped?.id ?? ""]),
          failure: end.failure,
          happened: end.happened,
        }),
        ...(failedTask === undefined ? {} : { supersedesTaskId: failedTask.id }),
        depth: (request.depth ?? 0) + 1,
      };
      const defer = () => {
        const key = batchKey(groupId, taker.id);
        keepDeferredTurns(key, [...(deferredTurns.current.get(key) ?? []), takeover]);
      };
      // A busy taker reads it when its run ends, with the replies that come in meanwhile; sent
      // now, its text would be fixed before those replies arrive. A paused one reads it on Resume.
      if (taker.pausedByUser === true || isAgentBusy(current, taker.id)) {
        defer();
        return;
      }
      holdFollowUp(groupId, () => {
        void sendGroupRequest({ ...takeover, hidden: true, takeover: true }).then((sent) => {
          if (sent) return;
          defer();
          wakeIdleManagerRef.current(groupId);
        });
      });
    },
    [holdFollowUp, keepDeferredTurns, sendGroupRequest],
  );

  /** Sends a handed-out task; one whose session never starts ends as failed instead of waiting. */
  const sendHandoff = useCallback(
    async (input: {
      groupId: string;
      agentId: string;
      text: string;
      handoff: { readonly fromAgentId: string; readonly taskId: string };
      depth: number;
    }): Promise<void> => {
      const taken = stateRef.current.tasks.find((task) => task.id === input.handoff.taskId);
      // Taken back before it was sent: its card waits in To do again.
      if (taken?.returned === true) return;
      if (await sendGroupRequest(input)) return;
      const current = stateRef.current;
      const next = failUnstartedTask(current, {
        taskId: input.handoff.taskId,
        at: nowIso(),
        newId,
      });
      if (next === current) return;
      stateRef.current = next;
      writeState.current(next);
      passOnStoppedWork(
        {
          groupId: input.groupId,
          agentId: input.agentId,
          text: input.text,
          handoffTaskId: input.handoff.taskId,
          depth: input.depth,
        },
        { workSoFar: "", happened: "did not get its task: its session could not start" },
      );
      wakeIdleManagerRef.current(input.groupId);
    },
    [passOnStoppedWork, sendGroupRequest],
  );

  /** Sends a standalone agent's chat message to its own harness session. */
  const sendAgentMessage = useCallback(
    async (input: { agentId: string; text: string }) => {
      await sendGroupRequest({ groupId: input.agentId, agentId: input.agentId, text: input.text });
    },
    [sendGroupRequest],
  );

  /** Runs a failed member's last request again in its session, with the same words and task. */
  const retryFailedRequest = useCallback(
    async (requestId: string): Promise<boolean> => {
      const current = stateRef.current;
      const failed = (current.groupRequests ?? []).find(
        (request) => request.id === requestId && request.status === "failed",
      );
      if (failed === undefined) return false;
      if (failedRequestForAgent(current, failed.agentId)?.id !== failed.id) return false;
      const sent = sendGroupRequest({
        groupId: failed.groupId,
        agentId: failed.agentId,
        text: failed.text,
        hidden: true,
        retriesRequestId: failed.id,
      });
      // Retry is the user letting the team work again.
      releaseTeamRef.current(failed.groupId);
      return sent;
    },
    [sendGroupRequest],
  );

  /**
   * Gets a member that stopped mid-run going again instead of failing its request: tells it to
   * continue in its own session, or moves it to a backup model (a new session when the harness
   * changes, told what was done so far). The request keeps running under a new turn.
   */
  const resumeGroupRequest = useCallback(
    async (
      requestId: string,
      step: RecoveryStep,
      stopped: {
        status: string;
        text: string;
        failure?: RunFailure | undefined;
        /** The stopped session's worktree, which a new session carries on in. */
        worktree?: { readonly path: string; readonly branch: string | null } | undefined;
        byUser?: boolean;
        processLost?: boolean;
      },
    ) => {
      const at = nowIso();
      const current = stateRef.current;
      const newSession = (step.kind === "switch" && step.newSession) || step.kind === "fresh";
      const resumed = resumeStoppedRequest(current, {
        requestId,
        step,
        status: stopped.status,
        at,
        turnMessageId: newMessageId(),
        threadId: newSession ? newThreadId() : undefined,
        failure: stopped.failure,
        workSoFar: stopped.text,
        ...(stopped.byUser === true ? { byUser: true } : {}),
        ...(stopped.processLost === true ? { processLost: true } : {}),
        newId,
      });
      if (resumed === null) return;
      stateRef.current = resumed.state;
      writeState.current(resumed.state);
      if (step.kind === "continue" && step.waitMs !== undefined) {
        // The new turn is not on the server yet; without this it reads as lost and is retired.
        deliveringRequestsRef.current.add(requestId);
        await new Promise((resolve) => setTimeout(resolve, step.waitMs));
        deliveringRequestsRef.current.delete(requestId);
        // The user may have stopped it, or another turn may have taken over, while it waited.
        const waited = (stateRef.current.groupRequests ?? []).find(
          (candidate) => candidate.id === requestId,
        );
        if (
          waited?.status !== "running" ||
          waited.stopRequested === true ||
          waited.turnMessageId !== resumed.request.turnMessageId
        ) {
          return;
        }
      }
      if (step.kind === "compact") {
        // Sent bare: the server turns exactly this text into the harness's own compaction.
        await deliverGroupTurn({
          requestId,
          agent: resumed.agent,
          group: resumed.group,
          threadId: resumed.request.threadId!,
          firstTurn: false,
          turnMessageId: resumed.request.turnMessageId!,
          text: COMPACT_COMMAND,
          heading: undefined,
          at,
          raw: true,
        });
        return;
      }
      await deliverGroupTurn({
        requestId,
        agent: resumed.agent,
        group: resumed.group,
        threadId: resumed.request.threadId!,
        firstTurn: resumed.newSession,
        reintroduce: !resumed.newSession && stopped.status === COMPACTED_STATUS,
        turnMessageId: resumed.request.turnMessageId!,
        text: continueTurnText({
          status: stopped.status,
          task: resumed.request.text,
          workSoFar: stopped.text,
          newSession: resumed.newSession,
        }),
        heading: turnHeading({ fromName: undefined, hidden: true }),
        at,
        ...(resumed.newSession && stopped.worktree !== undefined
          ? { worktree: stopped.worktree }
          : {}),
      });
    },
    [deliverGroupTurn],
  );

  /** One timer per team and agent: the wait before that agent's waiting messages go out. */
  const batchTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());

  /** Sends an agent's waiting team-chat messages now, as one request. */
  const flushGroupBatch = useCallback(
    (groupId: string, agentId: string) => {
      const key = batchKey(groupId, agentId);
      clearTimeout(batchTimers.current.get(key));
      batchTimers.current.delete(key);
      const batch = pendingBatches(stateRef.current).find(
        (candidate) => candidate.groupId === groupId && candidate.agentId === agentId,
      );
      if (batch === undefined) return;
      void sendGroupRequest({
        groupId,
        agentId,
        text: batch.text,
        batchedMessageIds: batch.messageIds,
      });
    },
    [sendGroupRequest],
  );

  const scheduleGroupBatch = useCallback(
    (groupId: string, agentId: string, delayMs: number) => {
      const key = batchKey(groupId, agentId);
      clearTimeout(batchTimers.current.get(key));
      batchTimers.current.set(
        key,
        setTimeout(() => flushGroupBatch(groupId, agentId), Math.max(0, delayMs)),
      );
    },
    [flushGroupBatch],
  );

  /**
   * Sends a team-chat message to an agent. With a reply delay it waits in the chat instead, and
   * every message to the same agent restarts the wait, so a thought typed as several short
   * messages reaches the agent as one request.
   */
  const queueGroupMessage = useCallback(
    (input: { groupId: string; agentId: string; text: string }) => {
      const group = stateRef.current.groups.find((candidate) => candidate.id === input.groupId);
      if (group === undefined) return;
      // The user going on in the chat dismisses the runs held for Continue: they end as stopped,
      // and their asker (or the manager) hears what they did with its next turn.
      for (const member of interruptedMembers(stateRef.current, group)) {
        for (const requestId of member.requestIds) {
          const held = (stateRef.current.groupRequests ?? []).find(
            (candidate) => candidate.id === requestId,
          )?.interrupted;
          if (held === undefined) continue;
          const marked = markStopRequested(stateRef.current, requestId);
          if (marked === stateRef.current) continue;
          writeState.current(marked);
          settleGroupSessionRequestRef.current(requestId, {
            succeeded: false,
            text: held.workSoFar,
            status: held.status,
          });
        }
      }
      const current = stateRef.current;
      const delayMs = replyDelaySeconds(group) * 1000;
      if (delayMs <= 0) {
        void sendGroupRequest(input);
        // The user's own message lets a team held since the app started work again.
        releaseTeamRef.current(input.groupId);
        return;
      }
      const next = queueBatchedMessage(current, { ...input, id: newId(), at: nowIso() });
      stateRef.current = next;
      writeState.current(next);
      scheduleGroupBatch(input.groupId, input.agentId, delayMs);
      releaseTeamRef.current(input.groupId);
    },
    [scheduleGroupBatch, sendGroupRequest],
  );

  /**
   * Takes back a waiting message before its wait ends. The agent's other waiting messages, if
   * any, go out when the wait from the last of them ends.
   */
  const unsendGroupMessage = useCallback(
    (groupId: string, messageId: string) => {
      const current = stateRef.current;
      const agentId = current.messages[groupId]?.find(
        (message) => message.id === messageId,
      )?.recipientId;
      const next = unsendWaitingMessage(current, { groupId, messageId });
      if (next === current || agentId == null) return;
      stateRef.current = next;
      writeState.current(next);
      const group = next.groups.find((candidate) => candidate.id === groupId);
      const rest = pendingBatches(next).find(
        (batch) => batch.groupId === groupId && batch.agentId === agentId,
      );
      if (rest === undefined || group === undefined) {
        const key = batchKey(groupId, agentId);
        clearTimeout(batchTimers.current.get(key));
        batchTimers.current.delete(key);
        return;
      }
      scheduleGroupBatch(
        groupId,
        agentId,
        batchDeadline(rest.lastAt, replyDelaySeconds(group)) - Date.now(),
      );
    },
    [scheduleGroupBatch],
  );

  /** Sends all of a team's waiting messages now ("Send now"). */
  const flushGroupBatches = useCallback(
    (groupId: string) => {
      for (const batch of pendingBatches(stateRef.current)) {
        if (batch.groupId === groupId) flushGroupBatch(batch.groupId, batch.agentId);
      }
      // Send now is the user's own message going out.
      releaseTeamRef.current(groupId);
    },
    [flushGroupBatch],
  );

  /**
   * Re-arms a team's waiting messages from their own deadlines after its reply delay changed, so
   * the countdown and the timer agree. A shorter delay (including "right away") sends now.
   */
  const rescheduleGroupBatches = useCallback(
    (groupId: string, delaySeconds: number) => {
      for (const wait of rescheduleWaits(stateRef.current, groupId, delaySeconds, Date.now())) {
        if (wait.delayMs <= 0) flushGroupBatch(wait.groupId, wait.agentId);
        else scheduleGroupBatch(wait.groupId, wait.agentId, wait.delayMs);
      }
    },
    [flushGroupBatch, scheduleGroupBatch],
  );

  const updateGroup = useCallback(
    (
      id: string,
      change: Partial<WorkspaceGroup> | ((group: WorkspaceGroup) => Partial<WorkspaceGroup>),
    ) => {
      const target = stateRef.current.groups.find((group) => group.id === id);
      if (target === undefined) return;
      const patch = typeof change === "function" ? change(target) : change;
      writeState.current((current) => {
        const before = teamManagerId(current.groups.find((group) => group.id === id));
        const next = enforceTeamManagers({
          ...current,
          groups: current.groups.map((group) => (group.id === id ? { ...group, ...patch } : group)),
          updatedAt: nowIso(),
        });
        const after = teamManagerId(next.groups.find((group) => group.id === id));
        // A new manager takes the old one's place in the workflow, and the old one takes its.
        return before === null || after === null || before === after
          ? next
          : swapManagerPlaces(next, id, before, after);
      });
      // Every caller that can change the delay goes through here, so waiting messages are
      // re-timed in one place rather than at each control.
      if (patch.replyDelaySeconds !== undefined) {
        rescheduleGroupBatches(
          id,
          replyDelaySeconds({ replyDelaySeconds: patch.replyDelaySeconds }),
        );
      }
    },
    [rescheduleGroupBatches],
  );

  // Messages left waiting by a reload go out when their wait ends (right away if it already has).
  // They wait for the server copy first, so a stale local batch is not sent over it.
  useEffect(() => {
    if (!restoredWorkReady) return;
    const timers = batchTimers.current;
    for (const batch of pendingBatches(stateRef.current)) {
      const group = stateRef.current.groups.find((candidate) => candidate.id === batch.groupId);
      // A team held since the app started sends them when the user lets it go.
      if (group === undefined || isTeamHeld(batch.groupId)) continue;
      const deadline = batchDeadline(batch.lastAt, replyDelaySeconds(group));
      scheduleGroupBatch(batch.groupId, batch.agentId, deadline - Date.now());
    }
    return () => {
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
    };
  }, [isTeamHeld, restoredWorkReady, scheduleGroupBatch]);

  /** What changes an asker's turn: whether members work in worktrees, so it merges their branches. */
  const inboxOptions = useCallback(
    (groupId: string): InboxOptions => {
      const current = stateRef.current;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      const tasks = new Map(current.tasks.map((task) => [task.id, task]));
      const requests = (current.groupRequests ?? []).filter(
        (request) => request.groupId === groupId,
      );
      const usedWorktree =
        group !== undefined &&
        (managerSettings(group).memberWorktrees ||
          requests.length === 0 ||
          requests.some((request) => {
            const task =
              request.handoffTaskId === undefined ? undefined : tasks.get(request.handoffTaskId);
            return task?.worktree !== false;
          }));
      return {
        worktrees: hookInput.isGitRepo === true && usedWorktree,
      };
    },
    [hookInput.isGitRepo],
  );

  /** One timer per team and asker: replies that come in within the manager wake delay wake it once. */
  const wakeTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  /** How many wakes are due; the team runtime stays mounted while one waits. */
  const [pendingManagerWakes, setPendingManagerWakes] = useState(0);

  /**
   * Wakes whoever asked. While others still work it waits the team's manager wake delay (not the
   * user's reply delay), timed from the first reply so close replies are read in one turn and a
   * steady stream cannot hold it back. The last reply wakes it right away.
   */
  const wakeAsker = useCallback(
    (turn: InboxTurn) => {
      // A team held since the app started wakes no one; letting it go reads every inbox again.
      if (isTeamHeld(turn.groupId)) return;
      const key = batchKey(turn.groupId, turn.agentId);
      const group = stateRef.current.groups.find((candidate) => candidate.id === turn.groupId);
      const delayMs = group === undefined ? 0 : managerWakeDelaySeconds(group) * 1000;
      const send = ({ stillWorking, ...due }: InboxTurn) =>
        void sendGroupRequest({
          ...due,
          hidden: true,
          ...(stillWorking ? { statusWake: true } : {}),
        });
      if (!turn.stillWorking || delayMs <= 0) {
        clearTimeout(wakeTimers.current.get(key));
        wakeTimers.current.delete(key);
        setPendingManagerWakes(wakeTimers.current.size);
        send(turn);
        return;
      }
      if (wakeTimers.current.has(key)) return;
      wakeTimers.current.set(
        key,
        setTimeout(() => {
          wakeTimers.current.delete(key);
          setPendingManagerWakes(wakeTimers.current.size);
          // Read again: the replies may have been heard meanwhile, or the asker got busy.
          const due = inboxTurn(
            stateRef.current,
            turn.agentId,
            turn.groupId,
            inboxOptions(turn.groupId),
          );
          if (due !== null) send(due);
        }, delayMs),
      );
      setPendingManagerWakes(wakeTimers.current.size);
    },
    [inboxOptions, isTeamHeld, sendGroupRequest],
  );

  useEffect(() => {
    const timers = wakeTimers.current;
    return () => {
      for (const timer of timers.values()) clearTimeout(timer);
      timers.clear();
    };
  }, []);

  /**
   * What reached an agent while it was busy or paused is read once its run ends or the user
   * resumes it, in one turn: a take-over held for it, with the replies waiting for it (see
   * repliesTurnText).
   */
  const readWaitingTurns = useCallback(
    (groupId: string, agentId: string) => {
      // A turn would end the pause.
      if (stateRef.current.agents.find((agent) => agent.id === agentId)?.pausedByUser === true) {
        return;
      }
      const heldKey = batchKey(groupId, agentId);
      const { tasks } = stateRef.current;
      const deferred = deferredTurns.current.get(heldKey) ?? [];
      // A card taken off the board or back to To do meanwhile needs no one to take it over.
      const due = deferred.filter(
        ({ supersedesTaskId: id }) =>
          id === undefined || tasks.some((task) => task.id === id && task.returned !== true),
      );
      if (due.length !== deferred.length) keepDeferredTurns(heldKey, due);
      const held = mergeDeferredTurns(due);
      if (held !== null && !isAgentBusy(stateRef.current, agentId)) {
        keepDeferredTurns(heldKey, []);
        holdFollowUp(groupId, () => {
          void sendGroupRequest({ ...held, hidden: true, takeover: true });
        });
        return;
      }
      // A held team's inboxes are read again when the user lets it go.
      if (isTeamHeld(groupId)) return;
      const missed = inboxTurn(stateRef.current, agentId, groupId, inboxOptions(groupId));
      if (missed === null) return;
      const { stillWorking: _stillWorking, ...turn } = missed;
      void sendGroupRequest({ ...turn, hidden: true });
    },
    [holdFollowUp, inboxOptions, isTeamHeld, keepDeferredTurns, sendGroupRequest],
  );
  useEffect(() => {
    readWaitingTurnsRef.current = readWaitingTurns;
  }, [readWaitingTurns]);

  /**
   * Wakes the manager when a run's end left the whole team idle: with the replies it has not read,
   * or once for the cards still in To do (see idleManagerTurn).
   */
  const wakeIdleManager = useCallback(
    (groupId: string, letGo = false) => {
      const current = stateRef.current;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      const managerId = group?.deputyId;
      if (group === undefined || managerId == null || isTeamHeld(groupId)) return;
      if (!teamStandsIdle(current, group, startingMembers.current)) return;
      const unread = inboxTurn(current, managerId, groupId, inboxOptions(groupId));
      if (unread !== null) {
        wakeAsker(unread);
        return;
      }
      const turn = idleManagerTurn(current, group, letGo);
      if (turn !== null) void sendGroupRequest({ ...turn, hidden: true });
    },
    [inboxOptions, isTeamHeld, sendGroupRequest, wakeAsker],
  );

  /**
   * Gives every free member of the team the next queued task it may take (see taskQueue), so a
   * member that finishes early starts on more work without waiting for the manager.
   */
  const dispatchQueue = useCallback(
    (groupId: string) => {
      const current = stateRef.current;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      const managerId = group?.deputyId;
      if (group === undefined || managerId == null || isGroupDeleted(group)) return;
      // Queued work waits while the team is held since the app started.
      if (isTeamHeld(groupId)) return;
      for (const request of requestsToRetry(current, groupId, managerId)) {
        if (!startingMembers.current.has(request.agentId)) void retryFailedRequest(request.id);
      }
      const picks = queueDispatch(current, {
        groupId,
        managerId,
        starting: startingMembers.current,
        handoffLimit: managerSettings(group).handoffLimit,
      });
      if (picks.length === 0) return;
      let tasks = current.tasks;
      const takenAt = nowIso();
      for (const { agent, task } of picks)
        tasks = takeQueuedTask(tasks, task.id, agent.id, takenAt);
      const next = { ...current, tasks };
      stateRef.current = next;
      writeState.current(next);
      for (const { agent, task } of picks) {
        void sendHandoff({
          groupId,
          agentId: agent.id,
          text: queuedTaskText(task, next.tasks),
          handoff: { fromAgentId: managerId, taskId: task.id },
          depth: task.depth ?? 1,
        });
      }
    },
    [isTeamHeld, retryFailedRequest, sendHandoff],
  );

  /**
   * The user's own queue edits, through the same QueueOps the manager's tools apply: add, edit,
   * reorder, remove and send now. A task a member already took is left alone.
   */
  const editTaskQueue = useCallback(
    (groupId: string, ops: ReadonlyArray<QueueOp>): ReadonlyArray<string> => {
      const current = stateRef.current;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      if (group === undefined || group.deputyId == null || isGroupDeleted(group)) return [];
      const result = applyQueueOps(current, {
        groupId,
        managerId: group.deputyId,
        ops,
        byUser: true,
        at: nowIso(),
        newId,
        depth: 1,
      });
      if (result.tasks !== current.tasks) {
        const next = { ...current, tasks: result.tasks, updatedAt: nowIso() };
        rememberRemovedTasks(current, next);
        stateRef.current = next;
        writeState.current(next);
        // Sending a card now is the user putting a team held since the app started to work.
        if (ops.some((op) => op.kind === "send")) releaseTeamRef.current(groupId);
        dispatchQueue(groupId);
      }
      return result.notes;
    },
    [dispatchQueue, rememberRemovedTasks],
  );

  // Once the server copy and Git status load, hand-offs a closed app left with no session fail.
  // Nothing else starts: a team held since the app started (teamStartupHold) waits for the
  // user. Only a team already let go this session (its runtime came back) carries on.
  useEffect(() => {
    if (!restoredWorkReady) return;
    const current = stateRef.current;
    const cleared = failStrandedHandoffs(current, { at: nowIso(), newId });
    if (cleared !== current) writeState.current(cleared);
    for (const group of stateRef.current.groups) {
      if (isTeamHeld(group.id)) continue;
      dispatchQueue(group.id);
      if (group.deputyId == null || isGroupDeleted(group)) continue;
      const missed = inboxTurn(stateRef.current, group.deputyId, group.id, inboxOptions(group.id));
      if (missed !== null) wakeAsker(missed);
    }
  }, [dispatchQueue, inboxOptions, isTeamHeld, restoredWorkReady, wakeAsker]);

  /**
   * Lets a team held since the app started work again: what its runs' ends held back goes out,
   * free members take queued tasks, agents with unread replies are woken, messages left waiting
   * go out when their wait ends, and a manager left idle hears of its open cards.
   */
  const releaseTeam = useCallback(
    (groupId: string) => {
      if (!isTeamHeld(groupId)) return;
      teamStartupHold.release(holdScope, groupId);
      const followUps = heldFollowUps.current.get(groupId) ?? [];
      heldFollowUps.current.delete(groupId);
      if (followUps.length > 0) countHeldFollowUps();
      for (const run of followUps) run();
      dispatchQueue(groupId);
      const group = stateRef.current.groups.find((candidate) => candidate.id === groupId);
      for (const agent of stateRef.current.agents) {
        // A turn already starting, such as the user's message, takes the replies with it.
        if (agent.groupId !== groupId || startingMembers.current.has(agent.id)) continue;
        const missed = inboxTurn(stateRef.current, agent.id, groupId, inboxOptions(groupId));
        if (missed !== null) wakeAsker(missed);
      }
      if (group === undefined) return;
      for (const batch of pendingBatches(stateRef.current)) {
        if (batch.groupId !== groupId) continue;
        const deadline = batchDeadline(batch.lastAt, replyDelaySeconds(group));
        scheduleGroupBatch(batch.groupId, batch.agentId, deadline - Date.now());
      }
      wakeIdleManager(groupId, true);
    },
    [
      countHeldFollowUps,
      dispatchQueue,
      holdScope,
      inboxOptions,
      isTeamHeld,
      scheduleGroupBatch,
      wakeAsker,
      wakeIdleManager,
    ],
  );
  useEffect(() => {
    releaseTeamRef.current = releaseTeam;
  }, [releaseTeam]);

  /** Ends a cancelled run in its session; one that cannot be reached says so in the chat. */
  const interruptCancelledRun = useCallback(
    async (target: { groupId: string; agentId: string; threadId: string }) => {
      const result = await interruptThreadTurnRef.current({
        environmentId: hookInput.environmentId as never,
        input: { threadId: target.threadId as never, reason: TEAM_CANCEL_STOP_REASON },
      });
      if (result._tag !== "Failure") return;
      writeState.current((current) => ({
        ...current,
        messages: {
          ...current.messages,
          [target.groupId]: [
            ...(current.messages[target.groupId] ?? []),
            {
              id: newId(),
              role: "system",
              text: msg(
                "@{name} could not be stopped, so its card stays in Working: {reason}. Press Stop on it to try again.",
                {
                  name: current.agents.find((agent) => agent.id === target.agentId)?.name ?? "",
                  reason: String(squashAtomCommandFailure(result)),
                },
              ),
              at: nowIso(),
              visibility: "group",
            },
          ],
        },
      }));
    },
    [hookInput.environmentId],
  );

  /**
   * Posts a harness session's answer to its group request. Tasks the deputy hands out in that
   * answer are then sent to each member's session, so the members actually do them.
   */
  const settleGroupSessionRequest = useCallback(
    (
      requestId: string,
      outcome: {
        succeeded: boolean;
        text: string;
        /** A stopped run's partial work, kept apart from a final answer. */
        workSoFar?: string;
        /** How the session's run ended, when it did not answer. */
        status?: string;
        /** The turn this outcome is for; an outcome for an earlier turn is ignored. */
        turnMessageId?: string;
        /** The run wrote nothing, so its turn stays out of the team chat. */
        silent?: boolean;
        mark?: TeamTaskMark | undefined;
        /** It wrote and sent nothing about a task handed to it, and may have called a tool. */
        unanswered?: boolean;
        /** A member was handed the task and wrote, sent and called nothing about it. */
        noReport?: boolean;
        /** The run's team_queue_* calls; of a stopped run, only its removals. */
        queueOps?: ReadonlyArray<QueueOp>;
        /** The run's team_cancel calls. */
        cancels?: ReadonlyArray<TeamCancel>;
        /** The run's team_task_return calls. */
        returns?: ReadonlyArray<TeamReturn>;
        /** Changes to the team's rules the run was asked for. */
        rules?: ReadonlyArray<TeamRuleChange>;
        /** The run's team_send messages. */
        sends?: ReadonlyArray<TeamSend>;
        /** A take-over turn edited files or committed instead of handing the work on. */
        overstepped?: boolean;
        /** The run is looping: settle it, then stop it in its session. */
        stopRun?: boolean;
        /** Why the team chat ends the run; absent for the user's Stop. */
        stopReason?: string;
        /** The worktree the session ran in, removed once a member's task is done. */
        worktreePath?: string | null;
        worktreeBranch?: string | null;
        /** The provider error that stopped the run. */
        failure?: RunFailure;
        /** The server or the agent's process died under the run; nobody stopped it. */
        processLost?: boolean;
      },
      harness?: { readonly id: string; readonly label: string; readonly model: string } | null,
    ) => {
      let current = stateRef.current;
      if (outcome.stopRun === true) {
        const looping = (current.groupRequests ?? []).find(
          (candidate) => candidate.id === requestId && candidate.status === "running",
        );
        if (looping?.threadId !== undefined) {
          // Settled first (below), so the run's "interrupted" end is not taken for a failure.
          const threadId = looping.threadId;
          const reason = teamChatStopReason(outcome);
          queueMicrotask(() => {
            void interruptThreadTurnRef.current({
              environmentId: hookInput.environmentId as never,
              input: {
                threadId: threadId as never,
                ...(reason === undefined ? {} : { reason }),
              },
            });
          });
        }
      }
      const existing = (current.groupRequests ?? []).find(
        (candidate) => candidate.id === requestId,
      );
      // A run that stopped and settled can still answer late: the same turn completing later
      // repairs a stopped/failed request that has no provider error.
      const revive =
        outcome.succeeded === true &&
        existing !== undefined &&
        (existing.status === "failed" || existing.status === "stopped") &&
        existing.lastFailure === undefined &&
        existing.turnMessageId !== undefined &&
        existing.turnMessageId === outcome.turnMessageId;
      if (existing !== undefined && existing.status !== "running" && !revive) return;
      const running = existing?.status === "running" ? existing : undefined;
      if (
        running !== undefined &&
        outcome.turnMessageId !== undefined &&
        running.turnMessageId !== outcome.turnMessageId
      ) {
        return;
      }
      // An interrupted run waiting for Continue keeps waiting; the user continues or stops it.
      if (running?.interrupted !== undefined && running.stopRequested !== true) {
        if (!outcome.succeeded) return;
      }
      if (!outcome.succeeded && running !== undefined && running.interrupted === undefined) {
        const removals = outcome.queueOps ?? [];
        const rules = outcome.rules ?? [];
        if (removals.length > 0 || rules.length > 0) {
          const before = current;
          current = keepStoppedTurnChanges(current, {
            request: running,
            removals,
            rules,
            at: nowIso(),
            newId,
          });
          rememberRemovedTasks(before, current);
          stateRef.current = current;
          writeState.current(current);
          current = stateRef.current;
        }
      }
      // A member that stopped mid-run is first told to continue, or moved to a backup model.
      const stoppedAgent = current.agents.find((agent) => agent.id === running?.agentId);
      const stoppedGroup = current.groups.find((group) => group.id === running?.groupId);
      // A new session for the same work carries on in the worktree the stopped run was using.
      const stoppedWorktree = recoveryWorktree(outcome, hookInput.workspaceRoot);
      // A team held since the app started starts nothing from a run's end (a run that ended
      // while the app was closed settles here when it opens): what the end would start waits for
      // the user to let the team go.
      const heldTeam = running !== undefined && isTeamHeld(running.groupId);
      // The session was compacting after it grew too long: continue on it, or on a new session
      // when the compaction failed.
      if (
        running?.compaction === "running" &&
        running.stopRequested !== true &&
        stoppedAgent !== undefined &&
        stoppedGroup !== undefined
      ) {
        const stoppedWork = running.stoppedWork ?? "";
        holdFollowUp(running.groupId, () => {
          void resumeGroupRequest(
            requestId,
            outcome.succeeded ? { kind: "continue" } : { kind: "fresh" },
            {
              status: outcome.succeeded ? COMPACTED_STATUS : (outcome.status ?? "failed"),
              text: stoppedWork,
              worktree: stoppedWorktree,
            },
          );
        });
        return;
      }
      // Stopped by the user with Stop all: the run waits for Continue or Dismiss instead of
      // ending. One member's Stop ends as stopped below, and its asker or the manager is told.
      if (
        !outcome.succeeded &&
        outcome.status !== undefined &&
        running?.stopRequested === true &&
        running.teamStop === true &&
        running.interrupted === undefined &&
        running.cancelledBy === undefined &&
        waitsForContinue(outcome.status, outcome.failure)
      ) {
        const held = holdInterruptedRequest(current, {
          requestId,
          status: outcome.status,
          workSoFar: outcome.workSoFar ?? outcome.text,
          worktree: stoppedWorktree,
          at: nowIso(),
          newId,
        });
        if (held !== current) {
          stateRef.current = held;
          writeState.current(held);
        }
        return;
      }
      if (
        !outcome.succeeded &&
        outcome.status !== undefined &&
        running?.stopRequested !== true &&
        running !== undefined &&
        stoppedAgent !== undefined &&
        stoppedGroup !== undefined
      ) {
        if (
          continuesAfterProcessLoss({
            group: stoppedGroup,
            request: running,
            processLost: outcome.processLost === true,
            heldTeam,
          })
        ) {
          void resumeGroupRequest(
            requestId,
            { kind: "continue" },
            {
              status: outcome.status,
              text: outcome.workSoFar ?? outcome.text,
              worktree: stoppedWorktree,
              processLost: true,
            },
          );
          return;
        }
        // Held since the app started: the run waits for Continue like an interrupted one,
        // instead of being retried or moved to a backup model by itself.
        if (waitsForContinue(outcome.status, outcome.failure) || heldTeam) {
          const held = holdInterruptedRequest(current, {
            requestId,
            status: outcome.status,
            workSoFar: outcome.workSoFar ?? outcome.text,
            worktree: stoppedWorktree,
            at: nowIso(),
            newId,
          });
          if (held !== current) {
            stateRef.current = held;
            writeState.current(held);
          }
          return;
        }
        const compactsSession = hookInput.canCompact ?? (() => true);
        const step = recoveryStep({
          group: stoppedGroup,
          agent: stoppedAgent,
          request: running,
          status: outcome.status,
          failure: outcome.failure,
          canCompact: compactsSession(stoppedAgent.providerInstanceId),
        });
        if (step !== null) {
          void resumeGroupRequest(requestId, step, {
            status: outcome.status,
            text: outcome.workSoFar ?? outcome.text,
            failure: outcome.failure,
            worktree: stoppedWorktree,
          });
          return;
        }
      }
      // A member whose run ended normally with its task unfinished (a turn an unstable provider
      // cut off, or no push when the task asked for one) is told to continue, as you would by hand.
      if (
        outcome.succeeded &&
        running !== undefined &&
        stoppedGroup !== undefined &&
        outcome.stopRun !== true &&
        outcome.silent !== true &&
        // It said itself where the task stands.
        outcome.mark === undefined &&
        !(outcome.sends ?? []).some((send) => sendHandsOutWork(send)) &&
        (outcome.queueOps ?? []).length === 0
      ) {
        // Its team_send messages are part of the answer ("pushed", the PR link).
        const reason = unfinishedReason({
          task: running.text,
          reply:
            outcome.noReport === true
              ? ""
              : [outcome.text, ...(outcome.sends ?? []).map((send) => send.message)].join("\n\n"),
        });
        const shouldNudge =
          reason !== null &&
          (shouldNudgeUnfinished(stoppedGroup, running) ||
            (reason === "cut off" && shouldNudgeCutOff(stoppedGroup, running)));
        // Held since the app started: its answer stands; the user's Continue all goes on.
        if (shouldNudge && !heldTeam) {
          void resumeGroupRequest(
            requestId,
            { kind: "continue" },
            { status: reason, text: outcome.text },
          );
          return;
        }
      }
      // Told to continue and still silent: nobody can call that task done. After a Stop it is that
      // stop. A manager's run just ends: after a failed one it would get no reminder (teamStandsIdle).
      const stopAsked = running?.stopRequested === true;
      if (
        outcome.noReport === true &&
        running !== undefined &&
        (stopAsked || running.agentId !== stoppedGroup?.deputyId)
      ) {
        settleGroupSessionRequestRef.current(requestId, {
          succeeded: false,
          ...(stopAsked
            ? { text: "", status: "interrupted", workSoFar: "" }
            : { text: outcome.text, failure: noReportFailure(stoppedAgent?.name ?? "") }),
          ...(outcome.turnMessageId === undefined ? {} : { turnMessageId: outcome.turnMessageId }),
          worktreePath: outcome.worktreePath ?? null,
          worktreeBranch: outcome.worktreeBranch ?? null,
        });
        return;
      }
      // The manager's team_cancel calls end those members' runs now that its turn is over. They
      // apply first, so work it cancels and queues again in one reply is not refused as running.
      // team_task_return takes cards back first; members still running on them stop like cancels.
      const returned =
        outcome.succeeded && running !== undefined && (outcome.returns ?? []).length > 0
          ? returnTeamCards(current, {
              groupId: running.groupId,
              returns: outcome.returns ?? [],
              by: current.agents.find((agent) => agent.id === running.agentId)?.name ?? "",
              at: nowIso(),
              newId,
            })
          : { state: current, cancels: [] };
      const allCancels = [...(outcome.cancels ?? []), ...returned.cancels];
      const cancelled =
        outcome.succeeded && running !== undefined && allCancels.length > 0
          ? applyTeamCancels(returned.state, {
              groupId: running.groupId,
              managerId: running.agentId,
              cancels: allCancels,
              at: nowIso(),
              newId,
            })
          : { state: returned.state, stop: [], held: [] };
      const staleRunningIds =
        existing === undefined
          ? []
          : (cancelled.state.groupRequests ?? [])
              .filter(
                (candidate) =>
                  candidate.id !== requestId &&
                  candidate.agentId === existing.agentId &&
                  candidate.status === "running" &&
                  candidate.interrupted === undefined &&
                  candidate.createdAt <= existing.createdAt,
              )
              .map((candidate) => candidate.id);
      const settled = settleGroupRequest(cancelled.state, {
        requestId,
        succeeded: outcome.succeeded,
        ...(revive ? { revive: true } : {}),
        // A reply held while the member was told to push carries the report; send both.
        text:
          outcome.succeeded && running?.unfinishedReply !== undefined
            ? joinUnfinishedReply(running.unfinishedReply, outcome.text)
            : outcome.text,
        ...(outcome.workSoFar === undefined ? {} : { workSoFar: outcome.workSoFar }),
        ...(outcome.status === undefined ? {} : { status: outcome.status }),
        ...(outcome.silent === true ? { silent: true } : {}),
        ...(outcome.unanswered === true ? { unanswered: true } : {}),
        ...(outcome.mark === undefined ? {} : { mark: outcome.mark }),
        ...(outcome.sends === undefined ? {} : { sends: outcome.sends }),
        ...(outcome.queueOps === undefined ? {} : { queueOps: outcome.queueOps }),
        ...(outcome.overstepped === true ? { overstepped: true } : {}),
        ...(outcome.failure === undefined ? {} : { failure: outcome.failure }),
        at: nowIso(),
        newId,
        harness: harness ?? null,
      });
      if (settled === cancelled.state) return;
      const next =
        outcome.succeeded && running !== undefined && (outcome.rules ?? []).length > 0
          ? applyRuleChanges(settled, {
              groupId: running.groupId,
              agentId: running.agentId,
              changes: outcome.rules ?? [],
              at: nowIso(),
              newId,
            })
          : settled;
      stateRef.current = next;
      writeState.current(next);
      for (const target of cancelled.stop) {
        if (target.threadId === undefined) continue;
        const threadId = target.threadId;
        queueMicrotask(() => {
          void interruptCancelledRun({ ...target, threadId });
        });
      }
      for (const target of cancelled.held) {
        const work = target.interrupted;
        if (work === undefined) continue;
        queueMicrotask(() =>
          settleGroupSessionRequestRef.current(target.id, {
            succeeded: false,
            text: work.workSoFar,
            status: work.status,
          }),
        );
      }
      // Only a request whose session refused to start ends with neither a run status nor a failure.
      const refused =
        !outcome.succeeded && outcome.status === undefined && outcome.failure === undefined;
      // The request now has its one final answer; no other client may settle it again. A refused
      // start may have gone through all the same: its lease runs out by itself, so a late answer
      // still counts, and nobody can start the same request again meanwhile.
      if (!refused) void releaseGroupRequest(requestId, true);
      for (const staleId of staleRunningIds) void releaseGroupRequest(staleId, true);
      const request = (next.groupRequests ?? []).find((candidate) => candidate.id === requestId);
      if (request === undefined) return;
      // Keep the worktree on its current branch until the task is really done: a turn that handed
      // work on must report back on the branch holding its own commits, not a fresh one.
      keepMemberWorktree(
        request,
        outcome.worktreePath,
        outcome.succeeded && memberTaskSettled(next, request),
      );
      const requestGroup = next.groups.find((candidate) => candidate.id === request.groupId);
      const completion = workspaceCompletionForSettledRequest({
        environmentId: hookInput.environmentId as never,
        request,
        agent: next.agents.find((candidate) => candidate.id === request.agentId),
        group: requestGroup,
      });
      if (completion !== null) publishWorkspaceCompletion(completion);
      let refreshed: Promise<void> | undefined;
      if (
        requestGroup !== undefined &&
        (request.agentId === requestGroup.deputyId || request.agentId === requestGroup.leaderId)
      ) {
        // A manager's turn may have written a task plan, proposal or workflow through MCP tools.
        // A workflow in its reply was applied here just now, and the server copy does not have
        // it yet: applied again over the merge, so its prompts and links are not taken back.
        const before = new Set(current.messages[request.groupId] ?? []);
        const applied = (next.messages[request.groupId] ?? []).find(
          (message) => message.workflowApplied === true && !before.has(message),
        );
        const code = applied === undefined ? null : extractMermaidBlock(applied.text);
        // Cards it just handed out or removed must not come back to be handed out a second time.
        rememberRemovedTasks(current, next);
        refreshed = refreshFromServer(
          (merged) =>
            code !== null && teamWorkflowLockReasonForGroup(merged, request.groupId) === null
              ? applyMermaidWorkflow(merged, {
                  groupId: request.groupId,
                  parentId: request.agentId,
                  code,
                  harness: harness ?? null,
                })
              : merged,
          new Set([request.groupId]),
        );
      }
      const known = new Set(current.tasks.map((task) => task.id));
      for (const task of next.tasks) {
        // Queued tasks wait for a free member instead (dispatchQueue below).
        if (known.has(task.id) || task.assignedBy !== request.agentId || task.queue !== undefined) {
          continue;
        }
        holdFollowUp(request.groupId, () => {
          void sendHandoff({
            groupId: request.groupId,
            agentId: task.agentId,
            text: task.title,
            handoff: { fromAgentId: request.agentId, taskId: task.id },
            depth: task.depth ?? 1,
          });
        });
      }
      // A member that just finished, and any the manager just queued for, take the next tasks;
      // before waking the asker, so it hears who is working on what.
      dispatchQueue(request.groupId);
      // A reply wakes whoever asked, like a message in a group chat (see wakeAsker).
      const report = reportBackTurn(stateRef.current, requestId, inboxOptions(request.groupId));
      if (
        report !== null &&
        managerWakes(stateRef.current, {
          requestId,
          managerId: report.agentId,
          involvement: managerSettings(
            next.groups.find((candidate) => candidate.id === request.groupId) ?? {},
          ).managerInvolvement,
        })
      ) {
        wakeAsker(report);
      }
      // Members the reply or its team_send messages @mentioned: a free one acts on it now.
      for (const mention of mentionTurns(
        stateRef.current,
        requestId,
        inboxOptions(request.groupId),
      )) {
        wakeAsker(mention);
      }
      // Not when the user stopped it; the next run that ends sends them.
      if (request.stopRequested !== true) readWaitingTurns(request.groupId, request.agentId);
      if (!outcome.succeeded) {
        passOnStoppedWork(request, {
          workSoFar: refused ? "" : (outcome.workSoFar ?? outcome.text),
          failure: outcome.failure,
          happened: refused ? `did not start its task: ${outcome.text.slice(0, 300)}` : undefined,
        });
      }
      // After a manager's turn, only once what its tools wrote is here, such as a plan that waits
      // for the user's approval.
      if (refreshed === undefined) wakeIdleManager(request.groupId);
      else void refreshed.finally(() => wakeIdleManager(request.groupId));
    },
    [
      dispatchQueue,
      holdFollowUp,
      hookInput.canCompact,
      hookInput.environmentId,
      interruptCancelledRun,
      hookInput.workspaceRoot,
      inboxOptions,
      isTeamHeld,
      refreshFromServer,
      rememberRemovedTasks,
      keepMemberWorktree,
      passOnStoppedWork,
      readWaitingTurns,
      releaseGroupRequest,
      resumeGroupRequest,
      sendHandoff,
      wakeAsker,
      wakeIdleManager,
    ],
  );
  useEffect(() => {
    settleGroupSessionRequestRef.current = settleGroupSessionRequest;
  }, [settleGroupSessionRequest]);
  useEffect(() => {
    dispatchQueueRef.current = dispatchQueue;
  }, [dispatchQueue]);
  useEffect(() => {
    wakeIdleManagerRef.current = wakeIdleManager;
  }, [wakeIdleManager]);

  const retireOrphanedGroupRequest = useCallback(
    (requestId: string) => {
      const current = stateRef.current;
      const request = (current.groupRequests ?? []).find((candidate) => candidate.id === requestId);
      if (request === undefined) return;
      const next = retireOrphanedRequest(current, requestId, nowIso());
      if (next === current) return;
      stateRef.current = next;
      writeState.current(next);
      void releaseGroupRequest(requestId, true);
      dispatchQueue(request.groupId);
      if (request.stopRequested !== true) readWaitingTurns(request.groupId, request.agentId);
      passOnStoppedWork(request, { workSoFar: "", happened: "did not finish: its run was lost" });
      wakeIdleManager(request.groupId);
    },
    [dispatchQueue, passOnStoppedWork, readWaitingTurns, releaseGroupRequest, wakeIdleManager],
  );

  const completeTeamTask = useCallback(
    (taskId: string) => {
      const current = stateRef.current;
      const result = completeTeamTaskInState(current, { taskId, at: nowIso() });
      if (result.state === current) return;
      stateRef.current = result.state;
      writeState.current(result.state);
      for (const requestId of result.releasedRequestIds) {
        void releaseGroupRequest(requestId, true);
      }
      for (const threadId of result.interruptedThreadIds) {
        void interruptThreadTurnRef.current({
          environmentId: hookInput.environmentId as never,
          input: { threadId: threadId as never },
        });
      }
      if (result.groupId !== null) dispatchQueue(result.groupId);
    },
    [dispatchQueue, hookInput.environmentId, releaseGroupRequest],
  );

  /**
   * The user's Return on a board card: takes the card back to To do (see returnTeamCards). A
   * member still running on it stops like a manager's team_cancel, keeping its work so far.
   */
  const returnTeamCard = useCallback(
    (taskId: string) => {
      const current = stateRef.current;
      const task = current.tasks.find((candidate) => candidate.id === taskId);
      const groupId = current.agents.find((agent) => agent.id === task?.agentId)?.groupId;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      if (task?.card === undefined || group === undefined) return;
      const at = nowIso();
      const returned = returnTeamCards(current, {
        groupId: group.id,
        returns: [{ cards: [task.card], reason: "" }],
        by: null,
        at,
        newId,
      });
      if (returned.state === current) return;
      const managerId = group.deputyId;
      const cancelled =
        returned.cancels.length > 0 && managerId != null
          ? applyTeamCancels(returned.state, {
              groupId: group.id,
              managerId,
              cancels: returned.cancels.map((cancel) => ({
                ...cancel,
                reason: TEAM_CARD_RETURNED_REASON,
              })),
              at,
              newId,
            })
          : { state: returned.state, stop: [], held: [] };
      stateRef.current = cancelled.state;
      writeState.current(cancelled.state);
      for (const target of cancelled.stop) {
        if (target.threadId === undefined) continue;
        void interruptCancelledRun({ ...target, threadId: target.threadId });
      }
      for (const target of cancelled.held) {
        const work = target.interrupted;
        if (work === undefined) continue;
        settleGroupSessionRequestRef.current(target.id, {
          succeeded: false,
          text: work.workSoFar,
          status: work.status,
        });
      }
    },
    [interruptCancelledRun],
  );

  /**
   * Stops a member's run from the team chat, like Stop in a chat: the session is interrupted and
   * the request ends as stopped by the user, without continuing or handing the work to anyone.
   */
  const stopGroupRequest = useCallback(
    async (requestId: string, options: { readonly teamStop?: boolean } = {}) => {
      const current = stateRef.current;
      const stopping = (current.groupRequests ?? []).find(
        (candidate) =>
          candidate.id === requestId &&
          candidate.status === "running" &&
          candidate.stopRequested === true,
      );
      if (stopping !== undefined) {
        // Stop again: the first Stop's run never reported its end (it ended while the app was
        // closed, or the agent ignores Stop), so nothing else will end this request.
        if (!(await claimGroupRequest(requestId))) return;
        settleGroupSessionRequest(requestId, {
          succeeded: false,
          text: "",
          workSoFar: "",
          status: "interrupted",
          ...(stopping.turnMessageId === undefined
            ? {}
            : { turnMessageId: stopping.turnMessageId }),
        });
        if (stopping.threadId !== undefined) {
          void interruptThreadTurnRef.current({
            environmentId: hookInput.environmentId as never,
            input: { threadId: stopping.threadId as never },
          });
        }
        return;
      }
      const marked = markStopRequested(current, requestId, options);
      if (marked === current) return;
      stateRef.current = marked;
      writeState.current(marked);
      const request = (marked.groupRequests ?? []).find((candidate) => candidate.id === requestId);
      if (request?.threadId === undefined) return;
      const result = await interruptThreadTurnRef.current({
        environmentId: hookInput.environmentId as never,
        input: { threadId: request.threadId as never },
      });
      if (result._tag === "Failure") {
        // The session could not be reached, so nothing will report the run's end: settle it here,
        // if this tab holds the request (one final answer, whoever stops it).
        if (!(await claimGroupRequest(requestId))) return;
        settleGroupSessionRequest(requestId, {
          succeeded: false,
          text: m(
            msg("Stopped. The session did not answer the stop: {reason}", {
              reason: String(squashAtomCommandFailure(result)),
            }),
          ),
          status: "interrupted",
        });
      }
    },
    [claimGroupRequest, hookInput.environmentId, settleGroupSessionRequest],
  );

  /**
   * Stop all: stops every running request and member session, and holds the team as when the
   * app opens, until the user continues, resumes, retries or writes in the chat. No member is
   * paused, so idle members are free again once the team is let go.
   */
  const stopTeam = useCallback(
    (groupId: string) => {
      const current = stateRef.current;
      const group = current.groups.find((candidate) => candidate.id === groupId);
      if (group === undefined) return;
      teamStartupHold.hold(holdScope, groupId);
      const running = workingMembers(current, group);
      const covered = new Set(running.map((member) => member.agent.id));
      // Stop all holds each run for Continue; one member's Stop ends its run as stopped.
      for (const member of running) void stopGroupRequest(member.requestId, { teamStop: true });
      // A hand-off the manager sent just before Stop has no run yet: marked, it never starts.
      for (const requestId of startingRequestIds(current, group)) {
        void stopGroupRequest(requestId, { teamStop: true });
      }
      for (const agent of current.agents) {
        if (agent.groupId !== groupId || covered.has(agent.id) || agent.threadId === undefined) {
          continue;
        }
        void interruptThreadTurnRef.current({
          environmentId: hookInput.environmentId as never,
          input: { threadId: agent.threadId as never },
        });
      }
    },
    [holdScope, hookInput.environmentId, stopGroupRequest],
  );

  /** Ends an interrupted member's request as stopped, without continuing it. */
  const dismissInterrupted = useCallback(
    (requestId: string) => {
      const current = stateRef.current;
      const held = (current.groupRequests ?? []).find((candidate) => candidate.id === requestId);
      if (held?.interrupted === undefined) return;
      const marked = markStopRequested(current, requestId);
      if (marked === current) return;
      stateRef.current = marked;
      writeState.current(marked);
      settleGroupSessionRequest(requestId, {
        succeeded: false,
        text: held.interrupted.workSoFar,
        status: held.interrupted.status,
      });
    },
    [settleGroupSessionRequest],
  );

  /**
   * Continues members whose runs were interrupted, as you would by typing "continue": once per
   * member, on its latest held request. Its other held requests are on the same session, which
   * that one continue picks up, so they are closed.
   */
  const continueInterrupted = useCallback(
    (requestIds: ReadonlyArray<string>) => {
      const latest = new Map<string, string>();
      const closed: Array<string> = [];
      for (const requestId of requestIds) {
        const request = (stateRef.current.groupRequests ?? []).find(
          (candidate) => candidate.id === requestId,
        );
        if (request?.status !== "running" || request.interrupted === undefined) continue;
        const previous = latest.get(request.agentId);
        if (previous !== undefined) closed.push(previous);
        latest.set(request.agentId, requestId);
      }
      for (const requestId of closed) dismissInterrupted(requestId);
      // Continue is the user letting the team work again.
      const groupIds = new Set(
        (stateRef.current.groupRequests ?? [])
          .filter((request) => latest.has(request.agentId) && requestIds.includes(request.id))
          .map((request) => request.groupId),
      );
      // Continue after Stop all resumes the members it continues.
      const resumed = resumeMembers(stateRef.current, new Set(latest.keys()));
      if (resumed !== stateRef.current) {
        stateRef.current = resumed;
        writeState.current(resumed);
      }
      for (const requestId of latest.values()) {
        const held = (stateRef.current.groupRequests ?? []).find(
          (candidate) => candidate.id === requestId,
        )?.interrupted;
        if (held === undefined) continue;
        void resumeGroupRequest(
          requestId,
          { kind: "continue" },
          { status: held.status, text: held.workSoFar, worktree: held.worktree, byUser: true },
        );
      }
      for (const groupId of groupIds) releaseTeam(groupId);
    },
    [dismissInterrupted, releaseTeam, resumeGroupRequest],
  );

  const addTeam = useCallback(
    (input: { group: WorkspaceGroup; agents: ReadonlyArray<WorkspaceAgent>; leaderId: string }) => {
      const group = input.group;
      // Already-grouped agents are dropped: this flow must never move an agent out of its team.
      const joining = input.agents.filter((agent) => agent.groupId === null);
      if (joining.length === 0) return;
      const memberIds = new Set(joining.map((agent) => agent.id));
      // Applied to the ref too, so the save that follows uploads the team just made.
      const current = stateRef.current;
      const next = addTeamToState(current, group, joining, input.leaderId);
      if (next === current) return;
      // A team made in this app session has nothing left from before to hold.
      teamStartupHold.release(holdScope, group.id);
      stateRef.current = next;
      writeState.current(next);
      setSelectedIds(new Set(memberIds));
      setActiveAgentId(input.leaderId);
      // Saved now, like a new agent: a team created on the way out must not outrun the debounce.
      if (serverReady) void saveNow();
    },
    [holdScope, saveNow, serverReady],
  );

  /**
   * Applies a manager's pending plan or workflow; the team's graph and tasks update at once, and
   * the decision is written to the server now so a later merge cannot show it as pending again.
   */
  const approveProposal = useCallback(
    (proposalId: string) => {
      const current = stateRef.current;
      const proposal = (current.proposals ?? []).find((candidate) => candidate.id === proposalId);
      if (proposal === undefined) return;
      if (proposal.kind === "workflow") {
        const groupId =
          current.agents.find((agent) => agent.id === proposal.createdBy)?.groupId ??
          proposal.agents
            .map((agent) => current.agents.find((candidate) => candidate.id === agent.id)?.groupId)
            .find((id) => id != null) ??
          null;
        if (groupId !== null && teamWorkflowLockReasonForGroup(current, groupId) !== null) {
          return;
        }
      }
      const applied =
        proposal.kind === "tasks"
          ? applyTaskPlanProposal(current, proposal.tasks)
          : applyWorkflowProposal(current, proposal);
      const next = addTombstones(
        {
          ...applied,
          proposals: (applied.proposals ?? []).filter((candidate) => candidate.id !== proposalId),
          updatedAt: nowIso(),
        },
        { proposals: [proposalId] },
      );
      stateRef.current = next;
      writeState.current(next);
      void saveNow();
    },
    [saveNow],
  );

  const rejectProposal = useCallback(
    (proposalId: string) => {
      const current = stateRef.current;
      if (!(current.proposals ?? []).some((proposal) => proposal.id === proposalId)) return;
      const next = addTombstones(
        {
          ...current,
          proposals: (current.proposals ?? []).filter((proposal) => proposal.id !== proposalId),
          updatedAt: nowIso(),
        },
        { proposals: [proposalId] },
      );
      stateRef.current = next;
      writeState.current(next);
      void saveNow();
    },
    [saveNow],
  );

  const hasOlderMessages = useCallback(
    (conversationId: string) => olderConversations.has(conversationId),
    [olderConversations],
  );

  /**
   * Fetches the page before the earliest loaded message and puts it in front of the conversation.
   * The server keeps the full history; the browser only carries the pages it has read.
   */
  const loadOlderMessages = useCallback(
    async (conversationId: string) => {
      if (!olderConversationsRef.current.has(conversationId)) return;
      const loaded = stateRef.current.messages[conversationId] ?? [];
      const before = loaded[0]?.id;
      if (before === undefined) return;
      const result = await getTeamWorkspaceRef.current({
        environmentId: input.environmentId as never,
        input: {
          projectId: input.projectId as never,
          messagesWindow: { conversationId, before, limit: OLDER_MESSAGE_PAGE },
        },
      });
      if (result._tag !== "Success") return;
      const page = (result.value.messages?.[conversationId] ??
        []) as ReadonlyArray<WorkspaceMessage>;
      if (page.length === 0) {
        setOlderConversations((current) => {
          const next = new Set(current);
          next.delete(conversationId);
          return next;
        });
        return;
      }
      writeState.current((current) => {
        const existing = current.messages[conversationId] ?? [];
        const known = new Set(existing.map((message) => message.id));
        const older = page.filter((message) => !known.has(message.id));
        if (older.length === 0) return current;
        return {
          ...current,
          messages: { ...current.messages, [conversationId]: [...older, ...existing] },
          updatedAt: nowIso(),
        };
      });
      const hasMore =
        result.value.olderMessages !== undefined
          ? result.value.olderMessages.includes(conversationId)
          : page.length >= OLDER_MESSAGE_PAGE;
      setOlderConversations((current) => {
        const next = new Set(current);
        if (hasMore) next.add(conversationId);
        else next.delete(conversationId);
        return next;
      });
    },
    [input.environmentId, input.projectId],
  );

  /**
   * Moves a team to another project's workspace: it keeps its members, chats and tasks, and
   * its members start fresh sessions in that project's folder. Saves first so nothing is lost.
   */
  const moveTeamToProject = useCallback(
    async (groupId: string, toProjectId: string): Promise<"moved" | "team-running" | "failed"> => {
      const saved = await saveNow();
      if (!saved.ok) return "failed";
      const result = await moveTeamWorkspaceTeam({
        environmentId: input.environmentId as never,
        input: {
          fromProjectId: input.projectId as never,
          toProjectId: toProjectId as never,
          groupId,
        },
      });
      if (result._tag !== "Success") return "failed";
      if (!result.value.moved) {
        return result.value.reason === "team-running" ? "team-running" : "failed";
      }
      // The server copy now has the team's tombstones; merging it drops the team here too.
      await refreshFromServer();
      return "moved";
    },
    [input.environmentId, input.projectId, moveTeamWorkspaceTeam, refreshFromServer, saveNow],
  );

  /** Teams held since the app started; their work waits for Continue all. */
  const heldTeamIds: ReadonlySet<string> = new Set(
    state.groups
      .filter((group) => isTeamHeldSinceStart(teamStartupHold, holdScope, state, group.id))
      .map((group) => group.id),
  );

  return {
    state,
    moveTeamToProject,
    heldTeamIds,
    /** Per team: what its runs' ends held back while it was held since the app started. */
    heldFollowUpCounts,
    /** The browser copy has loaded; before that `state` is an empty placeholder. */
    localReady: initialLoad !== null,
    /** Manager wakes scheduled or kept for an agent, so the team runtime must stay mounted. */
    pendingManagerWakes:
      pendingManagerWakes +
      state.agents.filter(
        (agent) => agent.groupId !== null && deferredKeys.has(batchKey(agent.groupId, agent.id)),
      ).length,
    stats,
    canOperate,
    saveError,
    selectedIds: selectedAgentIds,
    activeAgent,
    activeAgentId: resolvedActiveAgentId,
    connectMode,
    showDependenciesOnly,
    active,
    setConnectMode,
    setShowDependenciesOnly,
    setState,
    updateAgent,
    updateAgentModel,
    saveNow,
    addAgent,
    removeAgents,
    deleteThreadsWithHistory,
    removeAgentFromTeam,
    duplicateAgents,
    addEdge,
    updateEdge,
    removeEdge,
    groupAgents,
    updateGroup,
    removeGroup,
    deleteGroup,
    undoDeleteGroup,
    undoRemoveGroup,
    setViewport,
    toggleSelected,
    selectOnly,
    selectAll,
    addMessage,
    addConversationMessage,
    sendGroupRequest,
    claimGroupRequest,
    claimEndedRequest,
    sendAgentMessage,
    retryFailedRequest,
    queueGroupMessage,
    editTaskQueue,
    flushGroupBatches,
    unsendGroupMessage,
    settleGroupSessionRequest,
    retireOrphanedGroupRequest,
    isDeliveringRequest,
    completeTeamTask,
    returnTeamCard,
    startQueuedTurn,
    cancelQueuedTurn,
    stopGroupRequest,
    stopTeam,
    continueInterrupted,
    dismissInterrupted,
    approveProposal,
    rejectProposal,
    hasOlderMessages,
    loadOlderMessages,
    addTeam,
    pause: () => writeState.current((current) => pauseAgents(current)),
    resume: () => writeState.current((current) => resumeAgents(current)),
    reset: () => writeState.current((current) => resetAgents(current)),
  };
}
