/**
 * The manager (the team's AI deputy) comes packaged: a set of built-in rules every team gets and
 * nobody edits, plus a few settings with defaults the user can change per team.
 */

import { msg } from "gt-react";

import { DEFAULT_REPLY_DELAY_SECONDS, replyDelaySeconds } from "./replyBatching";
import type { DeputyDecisionPolicy, WorkspaceGroup } from "./types";

export interface ManagerSettings {
  /** How much the manager decides before asking the user. */
  readonly decidePolicy: DeputyDecisionPolicy;
  /** Seconds the team waits after the user's last message before answering. */
  readonly replyDelaySeconds: number;
  /** How many hand-offs one user message may set off before the team stops. */
  readonly handoffLimit: number;
  /** When a member stops before finishing, its work so far goes to the manager to hand on. */
  readonly takeOverStopped: boolean;
}

export const MANAGER_DEFAULTS: ManagerSettings = {
  decidePolicy: "balanced",
  replyDelaySeconds: DEFAULT_REPLY_DELAY_SECONDS,
  handoffLimit: 6,
  takeOverStopped: true,
};

export const HANDOFF_LIMIT_CHOICES: ReadonlyArray<number> = [3, 6, 10];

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
    "decidePolicy" | "replyDelaySeconds" | "handoffLimit" | "takeOverStopped"
  >,
): ManagerSettings {
  const limit = group.handoffLimit;
  return {
    decidePolicy: group.decidePolicy ?? MANAGER_DEFAULTS.decidePolicy,
    replyDelaySeconds: replyDelaySeconds(group),
    handoffLimit:
      limit === undefined || !Number.isInteger(limit) || limit < 1
        ? MANAGER_DEFAULTS.handoffLimit
        : limit,
    takeOverStopped: group.takeOverStopped ?? MANAGER_DEFAULTS.takeOverStopped,
  };
}
