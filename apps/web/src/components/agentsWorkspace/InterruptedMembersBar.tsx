import { T, useGT } from "gt-react";
import { PlayIcon, XIcon } from "lucide-react";

import { Button } from "../ui/button";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent } from "./types";

export interface InterruptedMember {
  readonly requestId: string;
  /** Every held request of the member; Continue and Dismiss act on all of them. */
  readonly requestIds: ReadonlyArray<string>;
  readonly agent: WorkspaceAgent;
}

/**
 * Members whose runs were interrupted (the app closed mid-run), above the composer. Nothing
 * continues on its own: Continue picks a member up where it stopped, Dismiss ends its request.
 */
export function InterruptedMembersBar({
  members,
  onContinue,
  onDismiss,
}: {
  members: ReadonlyArray<InterruptedMember>;
  onContinue: (requestIds: ReadonlyArray<string>) => void;
  onDismiss: (requestId: string) => void;
}) {
  const gt = useGT();
  if (members.length === 0) return null;
  return (
    <div className="mb-2 rounded-lg border border-border bg-muted/40 p-1.5 text-3xs">
      <div className="flex items-center gap-2 ps-0.5">
        <span className="min-w-0 flex-1 truncate text-muted-foreground">
          {gt(
            "{count, plural, one {A member was interrupted before finishing} other {{count} members were interrupted before finishing}}",
            { count: members.length },
          )}
        </span>
        <Button
          size="xs"
          variant="default"
          onClick={() => onContinue(members.flatMap((member) => member.requestIds))}
        >
          <PlayIcon className="size-3 fill-current" />
          {members.length === 1 ? <T>Continue</T> : <T>Continue all</T>}
        </Button>
      </div>
      <ul aria-label={gt("Interrupted")} className="mt-1 flex flex-wrap gap-1">
        {members.map(({ requestId, requestIds, agent }) => (
          <li
            key={requestId}
            className="flex items-center gap-1 rounded-md border border-border bg-background py-0.5 ps-1 pe-0.5"
          >
            <AgentAvatar name={agent.name} color={agent.color} avatar={agent.avatar} size="xs" />
            <span className="font-medium">@{agent.name}</span>
            {members.length === 1 ? null : (
              <Button
                size="icon-micro"
                variant="ghost"
                aria-label={gt("Continue {name}", { name: agent.name })}
                onClick={() => onContinue(requestIds)}
              >
                <PlayIcon className="size-3" />
              </Button>
            )}
            <Button
              size="icon-micro"
              variant="ghost"
              aria-label={gt("Dismiss {name}", { name: agent.name })}
              onClick={() => {
                for (const id of requestIds) onDismiss(id);
              }}
            >
              <XIcon className="size-3" />
            </Button>
          </li>
        ))}
      </ul>
    </div>
  );
}
