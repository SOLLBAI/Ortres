import { useGT } from "gt-react";
import { CircleCheckIcon, TriangleAlertIcon } from "lucide-react";

import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";
import { applyMermaidWorkflow } from "./workflowMermaid";
import { validateWorkflow, type WorkflowIssue } from "./workflowValidation";

/** Workflow check results: a green line when clean, otherwise one warning per issue. */
function WorkflowIssues({
  issues,
  agents,
}: {
  issues: ReadonlyArray<WorkflowIssue>;
  agents: ReadonlyArray<WorkspaceAgent>;
}) {
  const gt = useGT();
  const names = (ids: ReadonlyArray<string>) =>
    ids
      .map((id) => agents.find((agent) => agent.id === id)?.name ?? id)
      .slice(0, 6)
      .join(", ") + (ids.length > 6 ? "…" : "");

  const describe = (issue: WorkflowIssue): string => {
    const who = names(issue.agentIds);
    switch (issue.code) {
      case "unbounded-loop":
        return gt(
          "Loop with no limit: {who}. Add a cap on one link, e.g. |failure max 3|, or it could repeat forever.",
          { who },
        );
      case "too-deep":
        return gt(
          "{depth} levels below the manager (suggested ≤ {limit}): {who}. Group levels into sub-teams with their own lead.",
          { depth: issue.detail?.depth ?? 0, limit: issue.detail?.limit ?? 0, who },
        );
      case "too-many-reports":
        return gt(
          "{who} manages {reports} agents directly (suggested ≤ {limit}). Split them under a few leads.",
          { who, reports: issue.detail?.reports ?? 0, limit: issue.detail?.limit ?? 0 },
        );
      case "unreachable":
        return gt("The manager cannot reach: {who}. Link them to someone in the team.", { who });
      case "isolated":
        return gt("Not connected to anyone: {who}.", { who });
      case "missing-harness":
        return gt("No harness set: {who}.", { who });
    }
  };

  if (issues.length === 0) {
    return (
      <p className="flex items-center gap-1.5 text-3xs text-muted-foreground">
        <CircleCheckIcon className="size-3.5 text-success-foreground" />
        {gt("Workflow checks passed.")}
      </p>
    );
  }
  return (
    <ul className="space-y-1">
      {issues.map((issue) => (
        <li
          key={`${issue.code}:${issue.agentIds.join(",")}`}
          className="flex items-start gap-1.5 text-3xs text-warning-foreground"
        >
          <TriangleAlertIcon className="mt-px size-3.5 shrink-0" />
          <span>{describe(issue)}</span>
        </li>
      ))}
    </ul>
  );
}

/** Runs the checks for one team, optionally on the result of applying Mermaid code to it. */
export function TeamWorkflowChecks({
  state,
  groupId,
  deputyId,
  harness,
  code,
}: {
  state: AgentsWorkspaceState;
  groupId: string;
  deputyId: string | null;
  harness: { readonly id: string; readonly label: string; readonly model: string } | null;
  code?: string;
}) {
  const scope =
    code === undefined
      ? state
      : applyMermaidWorkflow(state, { groupId, parentId: deputyId, code, harness });
  const team = scope.agents.filter((agent) => agent.groupId === groupId);
  return <WorkflowIssues issues={validateWorkflow(team, scope.edges, deputyId)} agents={team} />;
}
