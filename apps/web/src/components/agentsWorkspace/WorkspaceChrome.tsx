import { useGT, useMessages } from "gt-react";
import { BotIcon } from "lucide-react";
import type { ReactNode } from "react";

import { cn } from "~/lib/utils";
import { isImageAvatar } from "./avatar";
import { AGENT_STATUS_LABELS, AGENT_STATUS_TONES, type AgentStatus } from "./types";

export function AgentAvatar({
  name,
  color,
  avatar,
  size = "md",
  square = false,
}: {
  name: string;
  color: string;
  /** A custom avatar: an emoji, text, or image source shown in a circle. */
  avatar?: string | undefined;
  size?: "xs" | "sm" | "md" | "lg";
  square?: boolean;
}) {
  const initials = name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase() ?? "")
    .join("");
  const custom = avatar !== undefined && avatar.trim() !== "";
  return (
    <span
      aria-hidden
      className={cn(
        "grid shrink-0 place-items-center overflow-hidden font-semibold text-foreground",
        square && !custom ? "rounded-lg" : "rounded-full",
        size === "xs" && "size-4 text-4xs",
        size === "sm" && "size-7 text-3xs",
        size === "md" && "size-9 text-2xs",
        size === "lg" && "size-11 text-xs",
      )}
      style={{
        background: `color-mix(in srgb, ${color} 26%, var(--card))`,
        boxShadow: `inset 0 0 0 1px color-mix(in srgb, ${color} 40%, transparent)`,
      }}
    >
      {custom ? (
        isImageAvatar(avatar) ? (
          <img src={avatar} alt="" className="size-full object-cover" />
        ) : (
          <span
            className={cn(
              size === "sm" && "text-sm",
              size === "md" && "text-base",
              size === "lg" && "text-xl",
            )}
          >
            {avatar}
          </span>
        )
      ) : (
        initials || <BotIcon className="size-4" />
      )}
    </span>
  );
}

export function StatusPill({
  status,
  failedCount = 0,
  className,
}: {
  status: AgentStatus;
  /** Teams only: how many members failed, shown with the attention status. */
  failedCount?: number;
  className?: string;
}) {
  const messages = useMessages();
  const gt = useGT();
  const tone = AGENT_STATUS_TONES[status];
  return (
    <span
      className={cn(
        "inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-3xs font-medium",
        className,
      )}
      style={{
        color: tone,
        backgroundColor: `color-mix(in srgb, ${tone} 14%, transparent)`,
      }}
    >
      <span className="size-1.5 rounded-full" style={{ backgroundColor: tone }} />
      {messages(AGENT_STATUS_LABELS[status])}
      {status === "attention" && failedCount > 0 ? (
        <>
          <span aria-hidden>{" · "}</span>
          <span className="opacity-80">
            {gt("{count, plural, one {{count} failed} other {{count} failed}}", {
              count: failedCount,
            })}
          </span>
        </>
      ) : null}
    </span>
  );
}

export function StatusDot({ status }: { status: AgentStatus }) {
  return (
    <span
      aria-hidden
      className="size-1.5 shrink-0 rounded-full"
      style={{ backgroundColor: AGENT_STATUS_TONES[status] }}
    />
  );
}

export function SegmentedTabs<T extends string>({
  tabs,
  value,
  onChange,
  className,
  fit = false,
}: {
  tabs: ReadonlyArray<{ id: T; label: ReactNode; badge?: ReactNode }>;
  value: T;
  onChange: (value: T) => void;
  /** Sizes the outer box; its width must come from the parent, not from the tabs. */
  className?: string;
  /** The tabs take only the width of their labels instead of filling the box. */
  fit?: boolean;
}) {
  // The size container is a wrapper sized by its parent. On the tab list itself, inline-size
  // containment counts the tabs as zero width, so a content-sized list collapsed to nothing.
  return (
    <div className={cn("@container/segmented-tabs flex min-w-0 max-w-full", className)}>
      <div
        role="tablist"
        className={cn(
          "flex max-w-full items-center gap-0.5 overflow-x-auto rounded-lg bg-muted/60 p-0.5",
          fit ? "w-fit" : "w-full",
        )}
      >
        {tabs.map((tab) => (
          <button
            key={tab.id}
            role="tab"
            type="button"
            aria-selected={value === tab.id}
            className={cn(
              "flex flex-1 items-center justify-center gap-1.5 rounded-md px-2 py-1 whitespace-nowrap text-3xs font-medium transition-colors",
              value === tab.id
                ? "bg-background text-foreground shadow-sm"
                : "text-muted-foreground hover:text-foreground",
            )}
            onClick={() => onChange(tab.id)}
          >
            <span className="whitespace-nowrap">{tab.label}</span>
            {tab.badge === undefined ? null : (
              <span className="rounded-full bg-muted px-1.5 text-4xs text-muted-foreground @max-[340px]/segmented-tabs:hidden">
                {tab.badge}
              </span>
            )}
          </button>
        ))}
      </div>
    </div>
  );
}
