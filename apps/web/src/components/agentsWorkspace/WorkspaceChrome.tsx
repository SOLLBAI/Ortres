import { useMessages } from "gt-react";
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

export function StatusPill({ status, className }: { status: AgentStatus; className?: string }) {
  const messages = useMessages();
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
  stretch = true,
}: {
  tabs: ReadonlyArray<{ id: T; label: ReactNode; badge?: ReactNode }>;
  value: T;
  onChange: (value: T) => void;
  className?: string;
  /**
   * Split the width evenly (default). With `false` each tab sizes to its label and badge, so a
   * label next to a badge is never cut to an ellipsis on a narrow bar.
   */
  stretch?: boolean;
}) {
  return (
    <div
      role="tablist"
      className={cn("flex items-center gap-0.5 rounded-lg bg-muted/60 p-0.5", className)}
    >
      {tabs.map((tab) => (
        <button
          key={tab.id}
          role="tab"
          type="button"
          aria-selected={value === tab.id}
          className={cn(
            "flex items-center justify-center gap-1.5 rounded-md py-1 text-3xs font-medium transition-colors",
            stretch ? "min-w-0 flex-1 px-2" : "shrink-0 px-2.5",
            value === tab.id
              ? "bg-background text-foreground shadow-sm"
              : "text-muted-foreground hover:text-foreground",
          )}
          onClick={() => onChange(tab.id)}
        >
          <span className={stretch ? "truncate" : "whitespace-nowrap"}>{tab.label}</span>
          {tab.badge === undefined ? null : (
            <span className="rounded-full bg-muted px-1.5 text-4xs text-muted-foreground">
              {tab.badge}
            </span>
          )}
        </button>
      ))}
    </div>
  );
}
