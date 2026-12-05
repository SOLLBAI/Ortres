import { scopeThreadRef } from "@t3tools/client-runtime/environment";
import { threadKey } from "@t3tools/client-runtime/state/entities";
import type { EnvironmentId, ThreadId } from "@t3tools/contracts";
import { T, useGT } from "gt-react";
import { ArrowLeftIcon, EyeIcon, MessagesSquareIcon, SquareIcon } from "lucide-react";

import { useThreadProjection } from "~/state/entities";
import { ReadOnlyThreadTimeline } from "../chat/ReadOnlyThreadTimeline";
import { Button } from "../ui/button";
import { MemberRequests } from "./MemberRequests";
import { AgentAvatar } from "./WorkspaceChrome";

const NO_ATTACHMENT_URLS: ReadonlyMap<string, string> = new Map();
const noAttachmentUrls = () => NO_ATTACHMENT_URLS;
const ignore = () => {};

/**
 * A team member's session in the page's main pane, drawn like a chat with an agent (the chat
 * page's own timeline) but read-only: where the composer would be there is a bar that sends you
 * back to the team chat, since messages to team members go through it. While the member works,
 * the bar has Stop, like a chat's, which stops it the way Stop in the team chat does.
 */
export function TeamSessionPane({
  agent,
  environmentId,
  cwd,
  onBack,
  running,
  opening = false,
}: {
  agent: {
    readonly name: string;
    readonly role: string;
    readonly color: string;
    readonly avatar?: string | undefined;
    readonly threadId: string;
  };
  environmentId: string;
  cwd: string | undefined;
  onBack: () => void;
  /** Set while the main pane switches from another session: a short, deliberate blank. */
  opening?: boolean | undefined;
  /** Set while the member is working; `stopping` once Stop was pressed. */
  running?: { readonly stopping: boolean; readonly onStop: () => void } | undefined;
}) {
  const gt = useGT();
  const ref = scopeThreadRef(environmentId as EnvironmentId, agent.threadId as ThreadId);
  const thread = useThreadProjection(ref);
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border px-2">
        <Button
          aria-label={gt("Back to team chat")}
          size="icon-xs"
          variant="ghost"
          onClick={onBack}
        >
          <ArrowLeftIcon className="size-3.5" />
        </Button>
        <AgentAvatar name={agent.name} color={agent.color} avatar={agent.avatar} size="sm" />
        <span className="truncate text-xs font-medium">
          {gt("{name}'s session", { name: agent.name })}
        </span>
        <span className="truncate text-4xs text-muted-foreground">{agent.role}</span>
        <span className="ms-auto inline-flex items-center gap-1 rounded-full bg-muted px-2 py-0.5 text-4xs text-muted-foreground">
          <EyeIcon className="size-3" />
          <T>Read-only</T>
        </span>
      </div>
      {opening ? (
        // The old session unmounts with its key; this keeps the pane's height and marks it busy.
        <div
          aria-busy="true"
          role="status"
          className="flex min-h-0 flex-1 items-center justify-center bg-background"
        >
          <p className="text-xs text-muted-foreground">
            <T>Opening session…</T>
          </p>
        </div>
      ) : thread === null ? (
        <p className="py-6 text-center text-xs text-muted-foreground">
          <T>Loading the session…</T>
        </p>
      ) : (
        // `data-chat-canvas` gives the timeline the gutters it has in a thread's own chat.
        <div
          data-chat-canvas
          className="flex min-h-0 flex-1 flex-col [--chat-lane-inset-end:0px] [--chat-lane-inset-start:0px] [--chat-timeline-gutter:0px]"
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
            {() => (
              // Where the composer would be: this session is watched here, not chatted with.
              <div className="chat-composer-lane shrink-0 pb-3">
                <MemberRequests
                  className="chat-content-lane mb-2"
                  environmentId={environmentId}
                  threadId={agent.threadId}
                  agentName={agent.name}
                />
                <div className="chat-content-lane flex items-center gap-2 rounded-xl border border-dashed border-border bg-muted/40 px-3 py-2 text-3xs text-muted-foreground">
                  <EyeIcon className="size-3.5 shrink-0" />
                  <span className="min-w-0 flex-1">
                    {gt("Read-only. Message @{name} from the team chat.", { name: agent.name })}
                  </span>
                  {running === undefined ? null : (
                    <Button
                      size="xs"
                      variant="destructive"
                      disabled={running.stopping}
                      aria-label={gt("Stop {name}", { name: agent.name })}
                      onClick={running.onStop}
                    >
                      <SquareIcon className="size-3 fill-current" />
                      {running.stopping ? <T>Stopping…</T> : <T>Stop</T>}
                    </Button>
                  )}
                  <Button size="xs" variant="outline" onClick={onBack}>
                    <MessagesSquareIcon className="size-3.5" />
                    <T>Team chat</T>
                  </Button>
                </div>
              </div>
            )}
          </ReadOnlyThreadTimeline>
        </div>
      )}
    </div>
  );
}
