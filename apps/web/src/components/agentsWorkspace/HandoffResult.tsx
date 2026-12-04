import { useGT } from "gt-react";
import { ChevronDownIcon, CircleCheckIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent } from "./types";

/**
 * A member's answer to a hand-off, folded to one line in the team chat: the work stays in its
 * session and the result goes back to whoever handed it out, so the chat shows only that it is
 * done unless you open it.
 */
export function HandoffResult({
  sender,
  text,
  time,
}: {
  sender: Pick<WorkspaceAgent, "name" | "color" | "avatar"> | null;
  text: string;
  time: string;
}) {
  const gt = useGT();
  const [open, setOpen] = useState(false);
  const firstLine = text.trim().split(/\r?\n/, 1)[0] ?? "";
  return (
    <div className="w-full max-w-[85%] rounded-xl border border-border/70 bg-muted/30 px-2.5 py-1.5">
      <button
        type="button"
        aria-expanded={open}
        className="flex w-full items-center gap-2 text-left text-3xs"
        onClick={() => setOpen((value) => !value)}
      >
        <CircleCheckIcon className="size-3.5 shrink-0 text-success-foreground" />
        {sender === null ? null : (
          <AgentAvatar name={sender.name} color={sender.color} avatar={sender.avatar} size="xs" />
        )}
        <span className="shrink-0 font-medium">
          {gt("@{name} finished", { name: sender?.name ?? gt("Agent") })}
        </span>
        <span className={cn("min-w-0 flex-1 text-muted-foreground", !open && "truncate")}>
          {open ? null : firstLine}
        </span>
        <span className="shrink-0 tabular-nums text-4xs text-muted-foreground">{time}</span>
        <ChevronDownIcon
          className={cn("size-3 shrink-0 transition-transform", open && "rotate-180")}
        />
      </button>
      {open ? (
        <p className="mt-1.5 whitespace-pre-wrap border-t border-border/60 pt-1.5 text-3xs leading-relaxed text-muted-foreground">
          {text}
        </p>
      ) : null}
    </div>
  );
}
