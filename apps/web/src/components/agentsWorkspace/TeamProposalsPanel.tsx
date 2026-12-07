import { T, useGT } from "gt-react";
import { CheckIcon, ClipboardListIcon, WorkflowIcon, XIcon } from "lucide-react";

import { Button } from "../ui/button";
import { workflowProposalChanges } from "./proposalDiff";
import type { WorkspaceAgent, WorkspaceEdge, WorkspaceProposal } from "./types";

/**
 * A manager's plan or workflow waiting for the team owner. Approving applies it to the team at
 * once; rejecting drops it. The manager can propose again.
 */
export function TeamProposalsPanel({
  proposals,
  members,
  edges,
  onApprove,
  onReject,
  readOnly = false,
}: {
  proposals: ReadonlyArray<WorkspaceProposal>;
  members: ReadonlyArray<WorkspaceAgent>;
  edges: ReadonlyArray<WorkspaceEdge>;
  onApprove: (proposalId: string) => void;
  onReject: (proposalId: string) => void;
  readOnly?: boolean;
}) {
  const gt = useGT();
  if (proposals.length === 0) return null;
  const nameOf = (id: string) => members.find((member) => member.id === id)?.name ?? id;
  return (
    <section className="shrink-0 space-y-2 border-b border-border bg-primary/5 px-3 py-3">
      <h2 className="flex items-center gap-1.5 text-3xs font-semibold uppercase tracking-widest text-muted-foreground">
        <ClipboardListIcon className="size-3" />
        <T>Waiting for your approval</T>
      </h2>
      {proposals.map((proposal) => {
        const changes = workflowProposalChanges(proposal, members, edges);
        return (
          <div
            key={proposal.id}
            className="flex flex-wrap items-start gap-2 rounded-xl border border-primary/30 bg-card px-3 py-2"
          >
            {proposal.kind === "workflow" ? (
              <WorkflowIcon className="mt-0.5 size-4 shrink-0 text-primary" />
            ) : (
              <ClipboardListIcon className="mt-0.5 size-4 shrink-0 text-primary" />
            )}
            <div className="min-w-40 flex-1">
              <p className="text-xs font-medium">
                {proposal.kind === "workflow" ? <T>Workflow</T> : <T>Task plan</T>}
                <span className="ms-1.5 font-normal text-muted-foreground">
                  {gt("from @{name}", { name: nameOf(proposal.createdBy) })}
                </span>
              </p>
              <p className="text-3xs text-muted-foreground">{proposal.summary}</p>
              {changes !== null && changes.prompts.length > 0 ? (
                <div className="mt-2 space-y-1.5 rounded-lg bg-muted/50 px-2 py-1.5">
                  <p className="text-3xs font-semibold uppercase tracking-wide text-muted-foreground">
                    <T>System prompt changes</T>
                  </p>
                  {changes.prompts.map((change) => (
                    <div key={change.agentId} className="space-y-0.5">
                      <p className="text-3xs font-medium">{change.name}</p>
                      {change.before.trim() === "" ? null : (
                        <p className="whitespace-pre-wrap break-words text-3xs text-muted-foreground line-through">
                          {change.before}
                        </p>
                      )}
                      <p className="whitespace-pre-wrap break-words text-3xs text-foreground">
                        {change.after}
                      </p>
                    </div>
                  ))}
                </div>
              ) : null}
              {changes !== null && changes.links.length > 0 ? (
                <div className="mt-2 space-y-1 rounded-lg bg-muted/50 px-2 py-1.5">
                  <p className="text-3xs font-semibold uppercase tracking-wide text-muted-foreground">
                    <T>Link changes</T>
                  </p>
                  <ul className="space-y-0.5">
                    {changes.links.map((change) => (
                      <li
                        key={`${change.change}-${change.sourceName}-${change.targetName}-${change.kind}-${change.condition}`}
                        className="text-3xs"
                      >
                        <span className="me-1 font-mono text-muted-foreground">
                          {change.change === "added" ? "+" : "−"}
                        </span>
                        <span className="font-medium">{change.sourceName}</span>
                        <span className="mx-1 text-muted-foreground">→</span>
                        <span className="font-medium">{change.targetName}</span>
                        <span className="ms-1 font-mono text-muted-foreground">{change.kind}</span>
                      </li>
                    ))}
                  </ul>
                </div>
              ) : null}
            </div>
            <div className="flex items-center gap-1.5">
              <Button size="xs" disabled={readOnly} onClick={() => onApprove(proposal.id)}>
                <CheckIcon className="size-3" />
                <T>Approve</T>
              </Button>
              <Button
                size="xs"
                variant="outline"
                disabled={readOnly}
                onClick={() => onReject(proposal.id)}
              >
                <XIcon className="size-3" />
                <T>Reject</T>
              </Button>
            </div>
          </div>
        );
      })}
    </section>
  );
}
