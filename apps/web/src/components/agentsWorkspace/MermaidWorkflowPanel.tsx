import { T, useGT, useMessages } from "gt-react";
import { BotIcon, CheckIcon, CopyIcon, RotateCcwIcon } from "lucide-react";
import { Suspense, useId, useState } from "react";

import { MermaidDiagram } from "../chat/MermaidDiagram";
import { RenderErrorBoundary } from "../RenderErrorBoundary";
import { Button } from "../ui/button";
import type { AgentsWorkspaceState, WorkspaceAgent } from "./types";
import { planMermaidWorkflow } from "./workflowMermaid";
import { TeamWorkflowChecks } from "./WorkflowIssues";

/**
 * Edit a team's workflow as Mermaid flowchart code: preview it, then apply it to the canvas.
 * The deputy can be asked to write the code when the user does not design it themselves.
 */
export function MermaidWorkflowPanel({
  currentCode,
  members,
  onApply,
  onAskDeputy,
  lockedReason = null,
  checkState,
  checkGroupId,
  checkDeputyId,
  checkHarness,
}: {
  /** The team's current workflow as Mermaid; the editor starts from it. */
  currentCode: string;
  members: ReadonlyArray<WorkspaceAgent>;
  onApply: (code: string) => void;
  onAskDeputy?: (() => void) | undefined;
  /** Why the workflow cannot be applied while the team works; null when it can. */
  lockedReason?: string | null;
  /** The team the code applies to, so the panel can show what the checks would say. */
  checkState: AgentsWorkspaceState;
  checkGroupId: string;
  checkDeputyId: string | null;
  checkHarness: { readonly id: string; readonly label: string; readonly model: string } | null;
}) {
  const gt = useGT();
  const messages = useMessages();
  const lockId = useId();
  const [code, setCode] = useState(currentCode);
  const [copied, setCopied] = useState(false);
  // The code last applied to the draft; the dialog only keeps it once the user saves.
  const [appliedCode, setAppliedCode] = useState<string | null>(null);
  const applied = appliedCode !== null && appliedCode === code;
  const locked = lockedReason !== null;
  const lockText = lockedReason === null ? null : messages(lockedReason);
  const plan = planMermaidWorkflow(code, members);
  const empty = plan.matched.size === 0 && plan.newNodes.length === 0;

  return (
    <div className="grid min-h-0 flex-1 grid-rows-2 gap-0 md:grid-cols-2 md:grid-rows-1">
      <div className="flex min-h-0 flex-col border-b border-border md:border-e md:border-b-0">
        <div className="flex items-center gap-1 border-b border-border px-2 py-1.5">
          <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
            <T>Mermaid code</T>
          </span>
          <span className="ms-auto flex items-center gap-1">
            {onAskDeputy === undefined ? null : (
              <Button
                size="xs"
                variant="outline"
                disabled={locked}
                title={lockText ?? undefined}
                onClick={onAskDeputy}
              >
                <BotIcon className="size-3.5" />
                <T>Ask manager to design</T>
              </Button>
            )}
            <Button
              size="xs"
              variant="ghost"
              aria-label={gt("Reset to the current workflow")}
              onClick={() => setCode(currentCode)}
            >
              <RotateCcwIcon className="size-3.5" />
            </Button>
            <Button
              size="xs"
              variant="ghost"
              aria-label={gt("Copy Mermaid code")}
              onClick={() => {
                void navigator.clipboard?.writeText(code).then(() => setCopied(true));
              }}
            >
              {copied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
            </Button>
          </span>
        </div>
        {lockText === null ? null : (
          <p
            id={lockId}
            role="status"
            className="border-b border-border bg-muted/40 px-3 py-1.5 text-3xs leading-relaxed text-muted-foreground"
          >
            {lockText}
          </p>
        )}
        <textarea
          aria-label={gt("Mermaid code")}
          aria-readonly={locked}
          aria-describedby={locked ? lockId : undefined}
          className="min-h-0 flex-1 resize-none bg-transparent p-3 font-mono text-xs text-foreground outline-none read-only:opacity-70"
          readOnly={locked}
          spellCheck={false}
          value={code}
          onChange={(event) => {
            setCode(event.currentTarget.value);
            setCopied(false);
          }}
        />
        <div className="space-y-1 border-t border-border px-3 py-2 text-3xs text-muted-foreground">
          <p>
            {gt("{matched} existing agents · {created} new · {links} links · {prompts} prompts", {
              matched: plan.matched.size,
              created: plan.newNodes.length,
              links: plan.links.length,
              prompts: plan.prompts.size,
            })}
          </p>
          {plan.newNodes.length === 0 ? null : (
            <p>
              {gt("New members (no role yet): {names}", {
                names: plan.newNodes.map((node) => node.label).join(", "),
              })}
            </p>
          )}
          {empty ? null : (
            <TeamWorkflowChecks
              state={checkState}
              groupId={checkGroupId}
              deputyId={checkDeputyId}
              harness={checkHarness}
              code={code}
            />
          )}
          {plan.errors.length === 0 ? null : (
            <p className="text-destructive-foreground">
              {gt("Skipped lines: {lines}", { lines: plan.errors.join(" · ") })}
            </p>
          )}
          <p>
            <T>
              Arrows: --&gt; delegates, -.-&gt; depends on, ==&gt; returns a result, --- talks to.
              Add |success|, |failure| or |approval| on an arrow for a condition and "max 3" to cap
              a loop. "%% prompt Node: …" sets that agent's system prompt. Applying replaces the
              team's links.
            </T>
          </p>
        </div>
      </div>
      <div className="flex min-h-0 flex-col">
        <div className="flex items-center border-b border-border px-2 py-1.5">
          <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
            <T>Preview</T>
          </span>
          <Button
            size="xs"
            className="ms-auto"
            disabled={empty || locked}
            title={lockText ?? undefined}
            onClick={() => {
              onApply(code);
              setAppliedCode(code);
            }}
          >
            <CheckIcon className="size-3.5" />
            {applied ? <T>Applied</T> : <T>Apply to workflow</T>}
          </Button>
        </div>
        {applied ? (
          <p
            role="status"
            className="border-b border-border bg-primary/10 px-3 py-1.5 text-3xs leading-relaxed text-foreground"
          >
            {gt(
              "Applied to the workflow draft ({prompts} prompts). Press Save to keep it, or Cancel to undo it.",
              { prompts: plan.prompts.size },
            )}
          </p>
        ) : null}
        <div className="min-h-0 flex-1 overflow-auto p-3">
          {empty ? (
            <p className="py-8 text-center text-2xs text-muted-foreground">
              <T>Write a flowchart to see it here.</T>
            </p>
          ) : (
            <RenderErrorBoundary
              resetKeys={[code]}
              fallback={
                <p className="py-8 text-center text-2xs text-muted-foreground">
                  <T>The preview could not be drawn. Check the code.</T>
                </p>
              }
            >
              <Suspense fallback={null}>
                <MermaidDiagram source={code} onExpand={() => {}} />
              </Suspense>
            </RenderErrorBoundary>
          )}
        </div>
      </div>
    </div>
  );
}
