import { scopeThreadRef } from "@ortres/client-runtime/environment";
import {
  derivePendingThreadRequests,
  type ThreadPendingApproval,
  type ThreadPendingUserInput,
} from "@ortres/client-runtime/state/thread-requests";
import type { EnvironmentId, ProviderApprovalDecision, ThreadId } from "@ortres/contracts";
import { T, useGT } from "gt-react";
import { CircleHelpIcon, ShieldQuestionIcon } from "lucide-react";
import { useState } from "react";

import { useThreadProjection } from "~/state/entities";
import { threadEnvironment } from "~/state/threads";
import { useOrchestrationCommand } from "~/state/use-orchestration-command";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Input } from "../ui/input";

type Question = ThreadPendingUserInput["questions"][number];
type Draft = { readonly picked: ReadonlyArray<string>; readonly text: string };

/** One question's answer as the provider takes it: typed text wins over picked options. */
export function questionAnswer(
  question: Pick<Question, "multiSelect" | "minSelections" | "maxSelections">,
  draft: Draft | undefined,
): string | ReadonlyArray<string> | null {
  const text = draft?.text.trim() ?? "";
  if (text.length > 0) {
    return question.multiSelect === true &&
      ((question.minSelections ?? 0) > 1 ||
        (question.maxSelections !== undefined && question.maxSelections < 1))
      ? null
      : text;
  }
  const picked = draft?.picked ?? [];
  if (picked.length === 0) return null;
  if (question.multiSelect !== true) return picked[0]!;
  if (
    picked.length < (question.minSelections ?? 0) ||
    (question.maxSelections !== undefined && picked.length > question.maxSelections)
  ) {
    return null;
  }
  return picked;
}

function QuestionCard({
  agentName,
  request,
  onAnswer,
}: {
  agentName: string;
  request: ThreadPendingUserInput;
  onAnswer: (answers: Record<string, string | ReadonlyArray<string>>) => Promise<void>;
}) {
  const gt = useGT();
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [sending, setSending] = useState(false);
  const answers = request.questions.map((question) =>
    questionAnswer(question, drafts[question.id]),
  );
  const complete = request.questions.every(
    (question, index) => answers[index] !== null || question.required === false,
  );
  const update = (id: string, change: (draft: Draft) => Draft) =>
    setDrafts((current) => ({ ...current, [id]: change(current[id] ?? { picked: [], text: "" }) }));
  return (
    <div className="flex max-h-full min-h-0 flex-col rounded-xl border border-warning/40 bg-warning/8 p-3">
      <p className="mb-2 flex shrink-0 items-center gap-1.5 text-2xs font-medium">
        <CircleHelpIcon className="size-3.5 text-warning" />
        {gt("@{name} is asking you", { name: agentName })}
      </p>
      <div className="grid min-h-0 gap-3 overflow-y-auto">
        {request.questions.map((question) => {
          const draft = drafts[question.id];
          return (
            <div key={question.id} className="grid gap-1.5">
              <p className="text-xs">{question.question}</p>
              {question.options.length === 0 ? null : (
                <div className="flex flex-wrap gap-1">
                  {question.options.map((option) => {
                    const value = option.value ?? option.label;
                    const selected = draft?.picked.includes(value) === true;
                    return (
                      <Button
                        key={value}
                        size="xs"
                        variant={selected ? "default" : "outline"}
                        title={option.description}
                        aria-pressed={selected}
                        onClick={() =>
                          update(question.id, (current) => ({
                            text: "",
                            picked: selected
                              ? current.picked.filter((item) => item !== value)
                              : question.multiSelect === true
                                ? question.maxSelections !== undefined &&
                                  current.picked.length >= question.maxSelections
                                  ? current.picked
                                  : [...current.picked, value]
                                : [value],
                          }))
                        }
                      >
                        {option.label}
                      </Button>
                    );
                  })}
                </div>
              )}
              {question.allowCustomAnswer === false ? null : (
                <Input
                  size="sm"
                  aria-label={gt("Answer for {name}", { name: agentName })}
                  placeholder={gt("Type an answer")}
                  value={draft?.text ?? ""}
                  onValueChange={(text) => update(question.id, () => ({ picked: [], text }))}
                />
              )}
            </div>
          );
        })}
      </div>
      <div className="sticky bottom-0 mt-2 flex shrink-0 justify-end bg-warning/8 pt-1">
        <Button
          size="xs"
          disabled={!complete || sending}
          onClick={() => {
            const out: Record<string, string | ReadonlyArray<string>> = {};
            request.questions.forEach((question, index) => {
              const answer = answers[index];
              if (answer != null) out[question.id] = answer;
            });
            setSending(true);
            void onAnswer(out).finally(() => setSending(false));
          }}
        >
          <T>Send answer</T>
        </Button>
      </div>
    </div>
  );
}

function ApprovalCard({
  agentName,
  request,
  onDecide,
}: {
  agentName: string;
  request: ThreadPendingApproval;
  onDecide: (decision: ProviderApprovalDecision) => Promise<void>;
}) {
  const gt = useGT();
  const [sending, setSending] = useState(false);
  const decide = (decision: ProviderApprovalDecision) => {
    setSending(true);
    void onDecide(decision).finally(() => setSending(false));
  };
  return (
    <div className="flex max-h-full min-h-0 flex-col rounded-xl border border-warning/40 bg-warning/8 p-3">
      <p className="mb-1 flex shrink-0 items-center gap-1.5 text-2xs font-medium">
        <ShieldQuestionIcon className="size-3.5 text-warning" />
        {gt("@{name} needs your approval", { name: agentName })}
      </p>
      <div className="min-h-0 overflow-y-auto">
        {request.detail === undefined ? null : (
          <pre className="max-h-32 overflow-auto rounded-md bg-muted px-2 py-1 font-mono text-3xs whitespace-pre-wrap">
            {request.detail}
          </pre>
        )}
        {request.reason === undefined ? null : (
          <p className="mt-1 text-3xs text-muted-foreground">{request.reason}</p>
        )}
      </div>
      <div className="sticky bottom-0 mt-2 flex shrink-0 flex-wrap justify-end gap-1 bg-warning/8 pt-1">
        <Button size="xs" variant="outline" disabled={sending} onClick={() => decide("decline")}>
          <T>Deny</T>
        </Button>
        <Button
          size="xs"
          variant="outline"
          disabled={sending}
          onClick={() => decide("acceptForSession")}
        >
          <T>Allow for this session</T>
        </Button>
        <Button size="xs" disabled={sending} onClick={() => decide("accept")}>
          <T>Allow</T>
        </Button>
      </div>
    </div>
  );
}

/**
 * The questions and approval requests a team member's session is waiting on, answered here. A
 * harness that asks the user something stops until it is answered; the team chat watches only
 * runs, so without this the member would wait forever.
 */
export function MemberRequests({
  environmentId,
  threadId,
  agentName,
  className,
}: {
  environmentId: string;
  threadId: string;
  agentName: string;
  className?: string;
}) {
  const ref = scopeThreadRef(environmentId as EnvironmentId, threadId as ThreadId);
  const thread = useThreadProjection(ref);
  const respondToUserInput = useOrchestrationCommand(threadEnvironment.respondToUserInput);
  const respondToApproval = useOrchestrationCommand(threadEnvironment.respondToApproval);
  if (thread === null) return null;
  const pending = derivePendingThreadRequests(thread.projection);
  // Questions answered by the next message end the run, so they reach the chat as its reply.
  const questions = pending.userInputs.filter(
    (request) => request.responseMode !== "message" && request.responseCapability === "live",
  );
  const approvals = pending.approvals.filter((request) => request.responseCapability === "live");
  if (questions.length === 0 && approvals.length === 0) return null;
  return (
    <div
      className={cn(
        "relative z-40 grid max-h-[min(40dvh,24rem)] min-h-0 gap-2 overflow-y-auto pb-safe",
        className,
      )}
    >
      {questions.map((request) => (
        <QuestionCard
          key={request.requestId}
          agentName={agentName}
          request={request}
          onAnswer={async (answers) => {
            await respondToUserInput({
              environmentId: environmentId as EnvironmentId,
              input: { threadId: threadId as ThreadId, requestId: request.requestId, answers },
            });
          }}
        />
      ))}
      {approvals.map((request) => (
        <ApprovalCard
          key={request.requestId}
          agentName={agentName}
          request={request}
          onDecide={async (decision) => {
            await respondToApproval({
              environmentId: environmentId as EnvironmentId,
              input: { threadId: threadId as ThreadId, requestId: request.requestId, decision },
            });
          }}
        />
      ))}
    </div>
  );
}
