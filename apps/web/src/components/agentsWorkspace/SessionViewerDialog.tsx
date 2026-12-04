import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import { threadKey } from "@t3tools/client-runtime/state/entities";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { T, useGT } from "gt-react";
import { EyeIcon } from "lucide-react";

import { useThreadProjection } from "~/state/entities";
import { ReadOnlyThreadTimeline } from "../chat/ReadOnlyThreadTimeline";
import { Dialog, DialogDescription, DialogHeader, DialogPopup, DialogTitle } from "../ui/dialog";

const NO_ATTACHMENT_URLS: ReadonlyMap<string, string> = new Map();
const noAttachmentUrls = () => NO_ATTACHMENT_URLS;
const ignore = () => {};

/** The session drawn by the chat page's own timeline (tools, work log, plans), read-only. */
function SessionTimeline({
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
  if (thread === null) {
    return (
      <p className="py-6 text-center text-xs text-muted-foreground">
        <T>Loading the session…</T>
      </p>
    );
  }
  return (
    // `data-chat-canvas` gives the timeline the gutters it has in a thread's own chat.
    <div
      data-chat-canvas
      className="flex h-full min-h-0 flex-col [--chat-lane-inset-end:0px] [--chat-lane-inset-start:0px] [--chat-timeline-gutter:0px]"
    >
      <ReadOnlyThreadTimeline
        threadKey={threadKey(ref)}
        environmentId={environmentId as EnvironmentId}
        markdownCwd={cwd}
        projection={thread.projection}
        historyControls={undefined}
        attachmentUrls={noAttachmentUrls}
        onImageExpand={ignore}
        onFileOpen={ignore}
        renderHtmlRender={() => null}
      >
        {/* No composer: messages to this agent go through the team chat. */}
        {() => null}
      </ReadOnlyThreadTimeline>
    </div>
  );
}

/**
 * Watches one member's harness session the way the chat page shows a thread, without its
 * composer: the team page is for following the agents, and messages go through the team chat.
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
      <DialogPopup variant="work-window" bottomStickOnMobile={false} className="flex flex-col">
        <DialogHeader>
          <DialogTitle size="compact">
            {gt("{name}'s session", { name: session?.name ?? "" })}
          </DialogTitle>
          <DialogDescription>
            <EyeIcon className="me-1.5 inline size-3.5 align-[-2px]" />
            <T>View only. Message this agent from the team chat.</T>
          </DialogDescription>
        </DialogHeader>
        <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
          {session === null ? null : (
            <SessionTimeline environmentId={environmentId} threadId={session.threadId} cwd={cwd} />
          )}
        </div>
      </DialogPopup>
    </Dialog>
  );
}
