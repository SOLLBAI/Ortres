import type { WorkspaceAgent } from "./types";
import { newId, nowIso } from "./workspaceData";

/** What a copy keeps: everything but its saved profile, live session, worktree and queued work. */
type AgentConfiguration = Omit<
  WorkspaceAgent,
  | "profileId"
  | "threadId"
  | "sessionRosterKey"
  | "sessionTagged"
  | "pastSessions"
  | "worktreeRemoved"
  | "pendingReplies"
  | "reportedTaskIds"
  | "worktree"
  | "artifacts"
>;

function withoutLinks(agent: WorkspaceAgent): AgentConfiguration {
  const {
    profileId: _profileId,
    threadId: _threadId,
    sessionRosterKey: _sessionRosterKey,
    sessionTagged: _sessionTagged,
    pastSessions: _pastSessions,
    worktreeRemoved: _worktreeRemoved,
    pendingReplies: _pendingReplies,
    reportedTaskIds: _reportedTaskIds,
    worktree: _worktree,
    artifacts: _artifacts,
    ...configuration
  } = agent;
  void _profileId;
  void _threadId;
  void _sessionRosterKey;
  void _sessionTagged;
  void _pastSessions;
  void _worktreeRemoved;
  void _pendingReplies;
  void _reportedTaskIds;
  void _worktree;
  void _artifacts;
  return configuration;
}

/**
 * A fresh agent with the source's configuration only. Sharing `profileId` made "Update profile"
 * overwrite the original's profile, and sharing `threadId` let the copy write into its session.
 */
export function duplicateAgent(agent: WorkspaceAgent): WorkspaceAgent {
  return {
    ...withoutLinks(agent),
    id: newId(),
    name: `${agent.name} copy`,
    parentId: null,
    status: "idle",
    progress: 0,
    x: agent.x + 40,
    y: agent.y + 40,
    createdAt: nowIso(),
    worktree: "",
    artifacts: [],
  };
}
