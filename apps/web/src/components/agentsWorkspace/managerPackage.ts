/**
 * The manager (the team's AI deputy) comes packaged: a set of built-in rules every team gets and
 * nobody edits, plus a few settings with defaults the user can change per team.
 */

import { msg } from "gt-react";

import { DEFAULT_REPLY_DELAY_SECONDS, replyDelaySeconds } from "./replyBatching";
import type {
  DeputyDecisionPolicy,
  ManagerInvolvement,
  WorkspaceAgent,
  WorkspaceGroup,
} from "./types";

/** A model to switch a stopped member to: a harness instance and one of its models. */
export interface BackupModel {
  readonly instanceId: string;
  /** The harness's name, shown in the chat when a member is moved to it. */
  readonly label?: string;
  readonly model: string;
}

export interface ManagerSettings {
  /** How much the manager decides before asking the user. */
  readonly decidePolicy: DeputyDecisionPolicy;
  /** Seconds the team waits after the user's last message before answering. */
  readonly replyDelaySeconds: number;
  /** Seconds a member's reply waits, while others still work, before it wakes the manager. */
  readonly managerWakeDelaySeconds: number;
  /** How many rounds of hand-offs one user message may start before the team stops. */
  readonly handoffLimit: number;
  /** When a member stops before finishing, its work so far goes to the manager to hand on. */
  readonly takeOverStopped: boolean;
  /** Which replies to queued tasks wake the manager. */
  readonly managerInvolvement: ManagerInvolvement;
  /**
   * The manager and deputy get their own git worktree. Off, they share the project folder; members
   * get a worktree for every task unless the manager marks it `worktree: false` (needsOwnWorktree).
   * Git projects only.
   */
  readonly memberWorktrees: boolean;
  /** Each task handed to a member runs in a new session of its own. */
  readonly newSessionPerTask: boolean;
  /** How many times a member that stopped is told to continue in its own session first. */
  readonly retryStopped: number;
  /** Models to switch a member to, in order, when continuing does not get it going again. */
  readonly backupModels: ReadonlyArray<BackupModel>;
  /** A manager's plans and workflows wait for the user before they are applied. */
  readonly requireApproval: boolean;
  /** Access level members who follow the team run with; null means no team default set. */
  readonly defaultExecutionMode: WorkspaceAgent["executionMode"] | null;
}

export const MANAGER_DEFAULTS: ManagerSettings = {
  decidePolicy: "balanced",
  replyDelaySeconds: DEFAULT_REPLY_DELAY_SECONDS,
  // Each member's reply reaches the manager as soon as it comes in.
  managerWakeDelaySeconds: 0,
  handoffLimit: 6,
  takeOverStopped: true,
  managerInvolvement: "balanced",
  // Off keeps the manager and deputy in the project folder; members still get a worktree unless a
  // task opts out with worktree: false.
  memberWorktrees: false,
  // A member keeps one session across tasks; a session grown too long is compacted, then restarted.
  newSessionPerTask: false,
  retryStopped: 1,
  backupModels: [],
  requireApproval: false,
  defaultExecutionMode: null,
};

/**
 * When the manager checks with the user, as one choice. "Ask me first" also holds its plans and
 * workflows for approval; a team saved with approval on shows as that choice.
 */
export function plansPolicy(
  settings: Pick<WorkspaceGroup, "decidePolicy" | "requireApproval">,
): DeputyDecisionPolicy {
  return settings.requireApproval === true
    ? "ask"
    : (settings.decidePolicy ?? MANAGER_DEFAULTS.decidePolicy);
}

export const plansPatch = (decidePolicy: DeputyDecisionPolicy) => ({
  decidePolicy,
  requireApproval: decidePolicy === "ask",
});

export const MANAGER_WAKE_DELAY_CHOICES: ReadonlyArray<number> = [0, 15, 30, 60];

/** The team's wait before a member's reply wakes the manager (see managerWakeDelaySeconds). */
export function managerWakeDelaySeconds(
  group: Pick<WorkspaceGroup, "managerWakeDelaySeconds">,
): number {
  const seconds = group.managerWakeDelaySeconds;
  return seconds === undefined || !Number.isFinite(seconds) || seconds < 0
    ? MANAGER_DEFAULTS.managerWakeDelaySeconds
    : seconds;
}

export const HANDOFF_LIMIT_CHOICES: ReadonlyArray<number> = [3, 6, 10];

export const MANAGER_INVOLVEMENT_CHOICES: ReadonlyArray<ManagerInvolvement> = [
  "low",
  "balanced",
  "high",
];

export const RETRY_STOPPED_CHOICES: ReadonlyArray<number> = [0, 1, 2, 3, 5];

/** What every manager does, whatever the team's settings; shown read-only. */
export const MANAGER_BUILT_INS: ReadonlyArray<string> = [
  msg("Receives your team messages and hands work to members with a tasks block."),
  msg("Talks to members like a group chat; members talk only along workflow links."),
  msg("Never claims to have handed out work it did not send."),
  msg("Does not do work itself that it handed to a member."),
  msg("No greetings, thanks or status pings; only results reach the chat."),
  msg("Batches the questions that need you into one message, with a recommendation."),
];

export function managerSettings(
  group: Pick<
    WorkspaceGroup,
    | "decidePolicy"
    | "replyDelaySeconds"
    | "managerWakeDelaySeconds"
    | "handoffLimit"
    | "takeOverStopped"
    | "managerInvolvement"
    | "memberWorktrees"
    | "newSessionPerTask"
    | "retryStopped"
    | "backupModels"
    | "requireApproval"
    | "defaultExecutionMode"
  >,
): ManagerSettings {
  const limit = group.handoffLimit;
  const retries = group.retryStopped;
  return {
    decidePolicy: group.decidePolicy ?? MANAGER_DEFAULTS.decidePolicy,
    replyDelaySeconds: replyDelaySeconds(group),
    managerWakeDelaySeconds: managerWakeDelaySeconds(group),
    handoffLimit:
      limit === undefined || !Number.isInteger(limit) || limit < 1
        ? MANAGER_DEFAULTS.handoffLimit
        : limit,
    takeOverStopped: group.takeOverStopped ?? MANAGER_DEFAULTS.takeOverStopped,
    managerInvolvement: MANAGER_INVOLVEMENT_CHOICES.includes(
      group.managerInvolvement ?? MANAGER_DEFAULTS.managerInvolvement,
    )
      ? (group.managerInvolvement ?? MANAGER_DEFAULTS.managerInvolvement)
      : MANAGER_DEFAULTS.managerInvolvement,
    memberWorktrees: group.memberWorktrees ?? MANAGER_DEFAULTS.memberWorktrees,
    newSessionPerTask: group.newSessionPerTask ?? MANAGER_DEFAULTS.newSessionPerTask,
    retryStopped:
      retries === undefined || !Number.isInteger(retries) || retries < 0
        ? MANAGER_DEFAULTS.retryStopped
        : retries,
    backupModels: group.backupModels ?? MANAGER_DEFAULTS.backupModels,
    requireApproval: group.requireApproval ?? MANAGER_DEFAULTS.requireApproval,
    defaultExecutionMode: group.defaultExecutionMode ?? null,
  };
}
