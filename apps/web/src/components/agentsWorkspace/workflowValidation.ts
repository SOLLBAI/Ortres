import {
  DEFAULT_WORKFLOW_LIMITS,
  validateWorkflow as validateSharedWorkflow,
  type WorkflowIssue,
  type WorkflowIssueCode,
  type WorkflowLimits,
} from "@t3tools/shared/teamWorkflow";

import type { WorkspaceAgent, WorkspaceEdge } from "./types";

export type { WorkflowIssue, WorkflowIssueCode, WorkflowLimits };
export { DEFAULT_WORKFLOW_LIMITS };

export function validateWorkflow(
  agents: ReadonlyArray<WorkspaceAgent>,
  edges: ReadonlyArray<WorkspaceEdge>,
  deputyId: string | null,
  limits: WorkflowLimits = DEFAULT_WORKFLOW_LIMITS,
): ReadonlyArray<WorkflowIssue> {
  return validateSharedWorkflow(agents, edges, deputyId, limits);
}
