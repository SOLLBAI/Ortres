import { msg } from "gt-react";
import { STATUS_PALETTE, type StatusTone } from "../../lib/statusPalette";

/** The role badge a team member carries: the AI manager, or the leader of a team you don't own. */
export type TeamMemberBadge = "manager" | "leader";

export type AgentStatus =
  | "idle"
  | "planning"
  | "running"
  | "waiting"
  | "blocked"
  | "attention"
  | "completed"
  | "failed"
  | "paused";

export type EdgeKind = "delegation" | "dependency" | "communication" | "result";
export type EdgeCondition = "always" | "success" | "failure" | "approval";

/** How often the deputy brings a question to the user instead of deciding it. */
export type DeputyDecisionPolicy = "decide" | "balanced" | "ask";

export interface WorkspaceAgent {
  readonly id: string;
  readonly name: string;
  readonly role: string;
  readonly specialization: string;
  readonly description?: string;
  readonly favorite?: boolean;
  /** A custom avatar: an emoji, text, or image source shown in a circle. */
  readonly avatar?: string | undefined;
  /** The agent profile this agent was saved as, so threads can start with it. */
  readonly profileId?: string;
  /** The real harness session (thread) that runs this agent's team requests. */
  readonly threadId?: string;
  /** The team roster and workflow its session last received, to resend them when they change. */
  readonly sessionRosterKey?: string;
  /** The app removed its session's worktree after a task; the next turn makes a fresh one. */
  readonly worktreeRemoved?: boolean;
  /**
   * The worktree a team member keeps across tasks. Its next task starts a new branch in it while
   * it is clean; `finished` says the last task ended, so the session's next turn does that too.
   */
  readonly keptWorktree?: { readonly path: string; readonly finished: boolean };
  /** Its session thread carries the team tag, so the chat page's sidebar leaves it out. */
  readonly sessionTagged?: boolean;
  /** The user paused this member: the queue and hand-offs skip it until resumed. */
  readonly pausedByUser?: boolean;
  /** Sessions it left for a new one, oldest first; archived once idle (see retiredSessions). */
  readonly pastSessions?: ReadonlyArray<WorkspacePastSession>;
  /** Replies to its hand-offs posted since its last turn; they go in front of the next one. */
  readonly pendingReplies?: ReadonlyArray<{
    readonly fromName: string;
    readonly text: string;
    /** The chat message it came in, so the member can answer it with team_send's `reply`. */
    readonly messageId?: string;
    /** It reached this member as an @mention, not as a reply to work it handed out. */
    readonly mention?: {
      readonly depth: number;
      /** The manager wrote it, so what the member answers goes back to the manager. */
      readonly byManager?: boolean;
      /** The answer to a message the manager wrote (see answersManager). */
      readonly report?: boolean;
    };
  }>;
  /**
   * Tasks whose results it already heard in a final-summary turn, so a late reply to the same
   * round does not build that summary again (see inboxTurn).
   */
  readonly reportedTaskIds?: ReadonlyArray<string>;
  readonly instructions: string;
  readonly status: AgentStatus;
  readonly progress: number;
  readonly currentTask: string;
  readonly providerInstanceId: string;
  readonly providerLabel: string;
  readonly model: string;
  /** Reasoning effort for the model, when it exposes a reasoning control. */
  readonly effort?: string | undefined;
  /** The provider this agent's current session was started with, to detect a switch. */
  readonly sessionProviderInstanceId?: string | undefined;
  readonly harness: string;
  readonly tools: ReadonlyArray<string>;
  readonly skills: ReadonlyArray<string>;
  readonly mcpServers?: ReadonlyArray<string>;
  readonly mcpTools?: ReadonlyArray<string>;
  readonly integrations?: ReadonlyArray<string>;
  readonly memory: "session" | "project" | "persistent";
  readonly executionMode: "manual" | "supervised" | "autonomous";
  /** Follows the team's default access level instead of its own `executionMode`. */
  readonly followsTeamAccess?: boolean;
  readonly maxDelegationDepth: number;
  readonly parentId: string | null;
  readonly groupId: string | null;
  readonly worktree: string;
  readonly artifacts: ReadonlyArray<string>;
  readonly color: string;
  readonly x: number;
  readonly y: number;
  readonly collapsed: boolean;
  readonly createdAt: string;
}

export interface WorkspaceEdge {
  readonly id: string;
  readonly source: string;
  readonly target: string;
  readonly kind: EdgeKind;
  readonly condition: EdgeCondition;
  /** How many times this link may be taken again in a loop (rework); unset means no cap. */
  readonly maxLoops?: number;
}

/**
 * How often replies to queued tasks wake the manager: only for trouble and the end (low), also
 * for tasks it asked to review and when the queue runs low (balanced), or for every reply (high).
 */
export type ManagerInvolvement = "low" | "balanced" | "high";

/** One short instruction the user set for the whole team. */
export interface TeamRule {
  readonly id: string;
  readonly text: string;
  /** The member that added it when the user asked in the chat; absent when typed in the panel. */
  readonly addedBy?: string;
}

/** A Markdown file of rules: sent in full to every member, or by name for them to open. */
export interface TeamRuleFile {
  readonly id: string;
  readonly name: string;
  readonly content: string;
  readonly sending: "always" | "when-needed";
}

export interface WorkspaceGroup {
  readonly id: string;
  readonly name: string;
  readonly description?: string;
  readonly color: string;
  /** The agent that receives team messages and delegates (the AI deputy for user-led teams). */
  readonly leaderId?: string | null;
  /** The AI deputy of a team the user leads. */
  readonly deputyId?: string | null;
  /** The user is the team leader; the deputy coordinates the agents on their behalf. */
  readonly ownerIsUser?: boolean;
  /** Access level members follow unless they set their own. */
  readonly defaultExecutionMode?: WorkspaceAgent["executionMode"];
  /** Decide-vs-ask policy the deputy follows for questions it could answer itself. */
  readonly decidePolicy?: DeputyDecisionPolicy;
  /** Seconds the team waits after your last message before sending; 0 sends right away. */
  readonly replyDelaySeconds?: number;
  /**
   * Seconds the manager waits after a member's reply, while others still work, so replies that
   * come in close together wake it once; 0 wakes it on every reply. Apart from replyDelaySeconds,
   * which only batches the user's own messages.
   */
  readonly managerWakeDelaySeconds?: number;
  /** How many rounds of hand-offs one user message may start (the team's round limit). */
  readonly handoffLimit?: number;
  /** A member that stops before finishing hands its work so far to the manager. */
  readonly takeOverStopped?: boolean;
  /** Which replies to queued tasks wake the manager (see managerWakes). */
  readonly managerInvolvement?: ManagerInvolvement;
  /** Each member's session works in its own git worktree, removed when its part is done. */
  readonly memberWorktrees?: boolean;
  /** The last card number given out on this team's board (see taskCards). */
  readonly cardCount?: number;
  /** Each task handed to a member starts a new session, so context does not pile up. */
  readonly newSessionPerTask?: boolean;
  /** Times a stopped member is told to continue in its own session first (see managerPackage). */
  readonly retryStopped?: number;
  /** Models a stopped member is switched to, in order, when continuing does not help. */
  readonly backupModels?: ReadonlyArray<{
    readonly instanceId: string;
    readonly label?: string;
    readonly model: string;
  }>;
  /** A manager's plan or workflow waits for the user's approval before it is applied. */
  readonly requireApproval?: boolean;
  /** The user's rules for this team, sent to every member (see teamUserRules). */
  readonly rules?: ReadonlyArray<TeamRule>;
  readonly ruleFiles?: ReadonlyArray<TeamRuleFile>;
  /** False stops members from adding rules, even when asked in the chat. */
  readonly rulesFromChat?: boolean;
  readonly favorite?: boolean;
  /** A custom avatar: an emoji, text, or image source shown in a circle. */
  readonly avatar?: string | undefined;
  readonly collapsed: boolean;
  /** Set when the team is soft-deleted; it is purged with its agents an hour later. */
  readonly deletedAt?: string | undefined;
  /** Set with `deletedAt` when the user chose to delete its members' sessions on purge. */
  readonly deleteSessions?: boolean | undefined;
}

export interface WorkspaceTask {
  readonly id: string;
  readonly agentId: string;
  readonly title: string;
  readonly description?: string;
  readonly status: "queued" | "running" | "completed" | "failed" | "stopped";
  readonly progress: number;
  readonly startedAt: string;
  readonly finishedAt: string | null;
  readonly result: string;
  /** A stopped task's partial text, kept apart from `result` (which only holds an answer). */
  readonly workSoFar?: string;
  /** Taken back to To do by the manager or the user (team_task_return): nobody is on its card. */
  readonly returned?: boolean;
  /**
   * Being taken back: how its card waits in To do once this task's run has really ended (see
   * arriveReturnedCards). Until then the card stays in Working.
   */
  readonly returning?: {
    /** The card's new text; left out, it keeps its own. */
    readonly task?: string;
    readonly pool?: ReadonlyArray<string>;
    readonly manual?: boolean;
    /** Its place in To do, from 1; left out, the end of the queue. */
    readonly position?: number;
  };
  /**
   * Why its run ended without finishing it: the member marked it so (team_task_status), or wrote
   * no answer at all. `working` rests in Working; the others need someone.
   */
  readonly unfinished?: {
    readonly kind: "blocked" | "working" | "unanswered";
    readonly note?: string;
  };
  /** Its run was cancelled: the card rests in Working, stopped, until someone moves it. */
  readonly cancelled?: boolean;
  /** The card's own words, when `title` also carries the hand-off's message or earlier work. */
  readonly cardText?: string;
  /** What the team chat shows for this hand-off when its shared brief is already shown once. */
  readonly chatText?: string;
  /** The agent (the deputy) that handed this task to `agentId`; absent for the user's requests. */
  readonly assignedBy?: string;
  /** How many rounds deep this task is from the user's message (the team's round limit). */
  readonly depth?: number;
  /** The task the assigner was itself working on when it handed this out; replies go up it. */
  readonly parentTaskId?: string;
  /**
   * The task this one takes over after it failed (a retry on another member): its result and
   * status count for the original too, so a finished take-over is not reported as a failure.
   */
  readonly supersedes?: string;
  /**
   * A manager's take-over of a stopped member's task. The manager only hands the work on, so this
   * task finishing does not finish the original: the task it hands on (which supersedes this one)
   * has to.
   */
  readonly takeover?: boolean;
  /** Tasks that must finish first (set by a manager's task plan). */
  readonly dependsOn?: ReadonlyArray<string>;
  /** What the manager expects back from this task. */
  readonly expectedOutput?: string;
  /**
   * The manager's choice: true runs the task in a git worktree of its own, false in the project
   * folder. Left out, the member gets a worktree of its own (needsOwnWorktree).
   */
  readonly worktree?: boolean;
  /** The project to-do/backlog item this team task belongs to. */
  readonly parentTodoId?: string;
  /**
   * The task's card number on the team's board (`#N`), stable for good: a retry or take-over keeps
   * it (see taskCards).
   */
  readonly card?: number;
  /** The card this one is part of: the task it was handed on from, or a shared hand-out. */
  readonly cardParent?: number;
  /** Set on tasks handed out together with a shared brief, which gets a parent card of its own. */
  readonly cardBatch?: { readonly key: string; readonly title: string };
  /** Set on a task the manager queued (taskQueue); `agentId` is the manager until it is taken. */
  readonly queue?: {
    readonly groupId: string;
    /** The manager's name for it, unique among the waiting tasks. */
    readonly key: string;
    /** Members who may take it; absent means any member. */
    readonly pool?: ReadonlyArray<string>;
    /**
     * Waits in the pool until someone hands it out (`card #N`, team_queue_send or the user): the
     * queue never gives it to a free member by itself.
     */
    readonly manual?: boolean;
    /** Members who may not take it, even when the pool is open. */
    readonly exclude?: ReadonlyArray<string>;
    /** Keys of queued tasks that must be done first. */
    readonly after?: ReadonlyArray<string>;
    /** The task ids those keys resolved to when this task was queued. */
    readonly afterIds?: ReadonlyArray<string>;
    readonly urgent?: boolean;
    /** The manager reads the result before the work goes on. */
    readonly review?: boolean;
    /** The manager sent it to a member next (team_queue_send). */
    readonly next?: boolean;
    /** The user picked the member it goes to (Send now, or when adding the card). */
    readonly sentByUser?: boolean;
  };
}

/** A manager's task plan waiting for the user's approval. */
export interface WorkspaceTaskProposal {
  readonly id: string;
  readonly kind: "tasks";
  readonly createdBy: string;
  readonly createdAt: string;
  readonly summary: string;
  readonly goal?: string;
  readonly signature: string;
  readonly tasks: ReadonlyArray<WorkspaceTask>;
}

/** A manager's workflow waiting for the user's approval. */
export interface WorkspaceWorkflowProposal {
  readonly id: string;
  readonly kind: "workflow";
  readonly createdBy: string;
  readonly createdAt: string;
  readonly summary: string;
  readonly mermaid: string;
  readonly signature: string;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly agents: ReadonlyArray<{
    readonly id: string;
    readonly parentId: string | null;
    readonly instructions?: string;
    readonly x: number;
    readonly y: number;
  }>;
}

export type WorkspaceProposal = WorkspaceTaskProposal | WorkspaceWorkflowProposal;

export interface WorkspaceMessage {
  readonly id: string;
  readonly role: "user" | "agent" | "system";
  readonly text: string;
  readonly at: string;
  readonly senderId?: string | null;
  readonly recipientId?: string | null;
  readonly kind?: "text" | "task";
  readonly taskId?: string;
  /** Links a final group answer to the user request that asked for it. */
  readonly requestId?: string;
  readonly replyToId?: string;
  readonly final?: boolean;
  /** Session-only messages stay in the agent session and never render in the group. */
  readonly visibility?: "group" | "session";
  /** The ```mermaid workflow in this answer was applied to the team when it arrived. */
  readonly workflowApplied?: boolean;
  /** The team rule this system line announces, so the chat can undo or edit it. */
  readonly ruleId?: string;
  /** What that rule said before it was changed or removed; absent for a rule just added. */
  readonly ruleWas?: string;
  /** Waiting, with the user's other messages to the same agent, to be sent as one request. */
  readonly pending?: boolean;
}

/** A group-channel request whose single final answer is still outstanding. */
/** A session a member left when a new task (or a recovery) started a new one. */
export interface WorkspacePastSession {
  readonly threadId: string;
  /** What it was working on in that session. */
  readonly task: string;
  readonly endedAt: string;
  /** Set once the thread is archived, which also closes its provider session. */
  readonly archivedAt?: string;
}

export interface WorkspaceGroupRequest {
  readonly id: string;
  readonly groupId: string;
  readonly agentId: string;
  /** The user message id that started the request. */
  readonly messageId: string;
  readonly text: string;
  readonly status: "running" | "done" | "failed" | "stopped";
  readonly createdAt: string;
  /** When the client actually started sending the turn to the server (after worktree prep). */
  readonly dispatchedAt?: string;
  /** The harness session the request was sent to; absent for simulated (older) requests. */
  readonly threadId?: string;
  /** The user message of the session turn, which identifies the run that answers it. */
  readonly turnMessageId?: string;
  /** The hand-off this request answers; its reply goes to whoever handed it out. */
  readonly handoffTaskId?: string;
  /** Hand-offs between the user's message and this request (0 for the user's own). */
  readonly depth?: number;
  /** The manager's @mention started it: with no hand-off to answer, the manager hears it. */
  readonly answersManager?: boolean;
  /** Times this request was told to continue or moved to a backup model after stopping. */
  readonly attempt?: number;
  /** The models this request has run on, once it was moved to a backup (see stoppedRecovery). */
  readonly triedModels?: ReadonlyArray<string>;
  /**
   * The member's own model and session before this request moved it to a backup. The member
   * returns to them when the request settles, unless the user picked another model meanwhile.
   */
  readonly backupFrom?: {
    readonly instanceId: string;
    readonly label: string;
    readonly model: string;
    readonly threadId?: string;
  };
  /** The user pressed Stop: the run ends as stopped, without continuing or a take-over. */
  readonly stopRequested?: boolean;
  /** The stop came from Stop all: the run waits for Continue instead of ending as stopped. */
  readonly teamStop?: boolean;
  /** The manager ended this run with team_cancel; it settles without waiting for Continue. */
  readonly cancelledBy?: { readonly agentId: string; readonly reason: string };
  /** This turn took over a stopped member's work and should hand it on, not do it. */
  readonly takeover?: boolean;
  /** A wake while members it asked still work; an answer that does nothing stays in its session. */
  readonly statusWake?: boolean;
  /** The provider failure that last stopped it (see failureKey), to tell one that repeats. */
  readonly lastFailure?: string;
  /**
   * The member's provider instance and model when this request failed on a provider error (see
   * teamMemberModelKey). The queue skips the member while it still runs that model.
   */
  readonly failedOn?: string;
  /** The session was sent /compact for this request: running while it compacts, then done. */
  readonly compaction?: "running" | "done";
  /** The stopped run's work so far, kept while the session compacts. */
  readonly stoppedWork?: string;
  /**
   * A finished reply the member was told to complete (it did not say it pushed). Its report goes
   * to the team with the reply that follows, which often only says "already pushed".
   */
  readonly unfinishedReply?: string;
  /** It moved to a new session on the same model after its old one could not go on. */
  readonly freshSession?: boolean;
  /** Times the team continued it by itself after the server or its process died under it. */
  readonly processLosses?: number;
  /** The run was interrupted (the app closed mid-run) and waits for the user to press Continue. */
  readonly interrupted?: {
    readonly status: string;
    readonly workSoFar: string;
    readonly worktree?: { readonly path: string; readonly branch: string | null };
    /** The user stopped it and its asker (or the manager) was told then, not only on Dismiss. */
    readonly toldManager?: boolean;
    /** Held by Stop all, so the manager hears of it when it ends, even if another member asked. */
    readonly teamStop?: boolean;
  };
}

export interface WorkspaceEvent {
  readonly id: string;
  readonly at: string;
  readonly agentId: string | null;
  /** The team this event belongs to; workspace-level events have none. */
  readonly groupId?: string;
  readonly text: string;
  readonly tone: "info" | "success" | "warning" | "error";
}

export interface WorkspaceViewport {
  readonly x: number;
  readonly y: number;
  readonly zoom: number;
}

/**
 * Ids the user deleted or decided locally. A manager's turn writes an older server copy, so its
 * merge must not bring these back (see mergeTeamWorkspaceFromServer).
 */
export interface WorkspaceTombstones {
  readonly agents?: ReadonlyArray<string>;
  readonly groups?: ReadonlyArray<string>;
  readonly edges?: ReadonlyArray<string>;
  readonly proposals?: ReadonlyArray<string>;
}

/** A parent card on a team's board that is no task itself, such as a shared hand-out brief. */
export interface TeamCard {
  readonly number: number;
  readonly groupId: string;
  readonly title: string;
  /** The cardBatch key of the tasks under it. */
  readonly key: string;
  readonly parent?: number;
}

export interface AgentsWorkspaceState {
  readonly version: 1;
  readonly projectId: string;
  readonly agents: ReadonlyArray<WorkspaceAgent>;
  readonly edges: ReadonlyArray<WorkspaceEdge>;
  readonly groups: ReadonlyArray<WorkspaceGroup>;
  readonly tasks: ReadonlyArray<WorkspaceTask>;
  /** Board cards that are not a task of their own: the shared brief of a hand-out (taskCards). */
  readonly cards?: ReadonlyArray<TeamCard>;
  /** A manager's task plans and workflows waiting for the user's approval. */
  readonly proposals?: ReadonlyArray<WorkspaceProposal>;
  readonly tombstones?: WorkspaceTombstones;
  readonly messages: Readonly<Record<string, ReadonlyArray<WorkspaceMessage>>>;
  /** Group requests waiting for exactly one final answer; absent in older saved state. */
  readonly groupRequests?: ReadonlyArray<WorkspaceGroupRequest>;
  /**
   * Set once the pauses an older Stop all left on every member were cleared (see
   * clearStopAllPauses); pauses the user sets afterwards are kept.
   */
  readonly stopAllPausesCleared?: boolean;
  readonly events: ReadonlyArray<WorkspaceEvent>;
  readonly viewport: WorkspaceViewport;
  readonly updatedAt: string;
}

export const AGENT_STATUS_LABELS: Record<AgentStatus, string> = {
  idle: msg("Idle"),
  planning: msg("Planning"),
  running: msg("Running"),
  waiting: msg("Waiting"),
  blocked: msg("Blocked"),
  attention: msg("Needs attention"),
  completed: msg("Completed"),
  failed: msg("Failed"),
  paused: msg("Paused"),
};

export const TASK_STATUS_LABELS: Record<WorkspaceTask["status"], string> = {
  queued: msg("Queued"),
  running: msg("Running"),
  completed: msg("Completed"),
  failed: msg("Failed"),
  stopped: msg("Stopped"),
};

/** Where each agent status sits in the shared status palette (see statusPalette). */
export const AGENT_STATUS_TONE: Readonly<Record<AgentStatus, StatusTone>> = {
  idle: "idle",
  planning: "running",
  running: "running",
  waiting: "needs-you",
  blocked: "failed",
  attention: "needs-you",
  completed: "done",
  failed: "failed",
  paused: "idle",
};

/** Each agent status's theme color, for inline styles (canvas dots, pills, progress bars). */
export const AGENT_STATUS_TONES: Readonly<Record<AgentStatus, string>> = {
  idle: STATUS_PALETTE[AGENT_STATUS_TONE.idle].cssColor,
  planning: STATUS_PALETTE[AGENT_STATUS_TONE.planning].cssColor,
  running: STATUS_PALETTE[AGENT_STATUS_TONE.running].cssColor,
  waiting: STATUS_PALETTE[AGENT_STATUS_TONE.waiting].cssColor,
  blocked: STATUS_PALETTE[AGENT_STATUS_TONE.blocked].cssColor,
  attention: STATUS_PALETTE[AGENT_STATUS_TONE.attention].cssColor,
  completed: STATUS_PALETTE[AGENT_STATUS_TONE.completed].cssColor,
  failed: STATUS_PALETTE[AGENT_STATUS_TONE.failed].cssColor,
  paused: STATUS_PALETTE[AGENT_STATUS_TONE.paused].cssColor,
};

export const EDGE_COLORS: Record<EdgeKind, string> = {
  delegation: "#5b8cff",
  dependency: "#f2b84b",
  communication: "#b085ff",
  result: "#53d69a",
};

export const ROLE_COLORS = [
  "#5b8cff",
  "#53d69a",
  "#f2b84b",
  "#ff8a65",
  "#b085ff",
  "#40c4ff",
  "#ff6b7a",
  "#7cd6c8",
] as const;

export const NODE_WIDTH = 264;
export const NODE_HEIGHT = 168;
export const NODE_COLLAPSED_HEIGHT = 92;
export const GROUP_PADDING = 28;
