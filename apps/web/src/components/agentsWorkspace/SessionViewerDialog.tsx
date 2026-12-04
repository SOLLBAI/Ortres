import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import { threadRuntimeIsActive } from "@t3tools/client-runtime/state/models";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { T, useGT } from "gt-react";
import { EyeIcon } from "lucide-react";

import { useQuietThreadShell, useThreadProjection } from "~/state/entities";
import ChatMarkdown from "../ChatMarkdown";
import {
  Dialog,
  DialogDescription,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";

interface ViewedMessage {
  readonly id: string;
  readonly role: string;
  readonly text: string;
  readonly streaming: boolean;
}

/** The user and assistant messages of a session, in order; system notes stay out. */
export function viewableSessionMessages(
  messages: ReadonlyArray<ViewedMessage>,
): ReadonlyArray<ViewedMessage> {
  return messages.filter(
    (message) =>
      (message.role === "user" || message.role === "assistant") && message.text.trim().length > 0,
  );
}

function SessionTranscript({
  environmentId,
  threadId,
  cwd,
}: {
  environmentId: string;
  threadId: string;
  cwd: string | undefined;
}) {
  const ref = scopeThreadRef(environmentId as EnvironmentId, threadId as ThreadId);
  const thread = useThreadProjection(ref);
  const shell = useQuietThreadShell(ref);
  const running = threadRuntimeIsActive(shell?.runtime);

  if (thread === null) {
    return (
      <p className="py-6 text-center text-xs text-muted-foreground">
        <T>Loading the session…</T>
      </p>
    );
  }
  const messages = viewableSessionMessages(thread.projection.messages);
  return (
    <div className="space-y-3">
      {messages.length === 0 ? (
        <p className="py-6 text-center text-xs text-muted-foreground">
          <T>This session has no messages yet.</T>
        </p>
      ) : null}
      {messages.map((message) =>
        message.role === "user" ? (
          <div key={message.id} className="flex justify-end">
            <div className="max-w-[85%] whitespace-pre-wrap rounded-2xl rounded-br-sm bg-muted px-3 py-2 text-xs">
              {message.text}
            </div>
          </div>
        ) : (
          <div key={message.id} className="min-w-0 text-xs">
            <ChatMarkdown
              text={message.text}
              cwd={cwd}
              environmentId={environmentId as EnvironmentId}
              threadRef={ref}
              isStreaming={message.streaming}
              headingLevelOffset={2}
            />
          </div>
        ),
      )}
      {running ? (
        <p className="flex items-center gap-1.5 text-4xs text-success-foreground">
          <span aria-hidden className="size-1.5 animate-pulse rounded-full bg-success" />
          <T>Working…</T>
        </p>
      ) : null}
    </div>
  );
}

/**
 * Watches one member's harness session without a composer: the team page is for following the
 * agents, and messages to them go through the team chat.
 */
export function SessionViewerDialog({
  session,
  environmentId,
  cwd,
  onClose,
}: {
  session: { readonly name: string; readonly threadId: string } | null;
  environmentId: string;
  cwd: string | undefined;
  onClose: () => void;
}) {
  const gt = useGT();
  return (
    <Dialog
      open={session !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="flex max-h-[85vh] max-w-3xl flex-col">
        <DialogHeader>
          <DialogTitle>{gt("{name}'s session", { name: session?.name ?? "" })}</DialogTitle>
          <DialogDescription>
            <EyeIcon className="me-1.5 inline size-3.5 align-[-2px]" />
            <T>View only. Message this agent from the team chat.</T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel className="min-h-0 flex-1 overflow-y-auto">
          {session === null ? null : (
            <SessionTranscript
              environmentId={environmentId}
              threadId={session.threadId}
              cwd={cwd}
            />
          )}
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}
