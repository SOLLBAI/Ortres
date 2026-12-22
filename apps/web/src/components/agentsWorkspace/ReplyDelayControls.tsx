import { T, useGT } from "gt-react";
import { ChevronDownIcon, ClockIcon, SendIcon } from "lucide-react";
import { useEffect, useState } from "react";

import { Button } from "../ui/button";
import {
  Menu,
  MenuGroup,
  MenuGroupLabel,
  MenuPopup,
  MenuRadioGroup,
  MenuRadioItem,
  MenuTrigger,
} from "../ui/menu";
import { REPLY_DELAY_CHOICES } from "./replyBatching";

function useDelayLabel() {
  const gt = useGT();
  return (seconds: number) =>
    seconds === 0
      ? gt("Right away")
      : seconds < 60
        ? gt("{count} sec", { count: seconds })
        : gt("{count} min", { count: seconds / 60 });
}

/**
 * How long the team waits after your last message before sending, under the team chat next to
 * the deputy's mode. Waiting lets several short messages reach the agent as one request.
 */
export function ReplyDelayMenu({
  value,
  onChange,
  disabled = false,
  inForm = false,
}: {
  value: number;
  onChange: (seconds: number) => void;
  disabled?: boolean;
  /** Sits beside its own label in a settings list, instead of under the chat. */
  inForm?: boolean;
}) {
  const gt = useGT();
  const label = useDelayLabel();
  return (
    <Menu>
      <MenuTrigger
        aria-label={gt("Reply after: {delay}", { delay: label(value) })}
        disabled={disabled}
        render={<Button size="xs" variant={inForm ? "outline" : "ghost"} />}
      >
        {inForm ? null : (
          <>
            <ClockIcon className="size-3" />
            <span className="text-muted-foreground">
              <T>Send:</T>
            </span>
          </>
        )}
        {label(value)}
        <ChevronDownIcon className="size-3 opacity-60" />
      </MenuTrigger>
      <MenuPopup align={inForm ? "end" : "start"} side={inForm ? "bottom" : "top"} className="w-64">
        <MenuGroup>
          <MenuGroupLabel>{gt("Reply after")}</MenuGroupLabel>
          <p className="px-2 pb-1 text-3xs leading-relaxed text-muted-foreground">
            <T>
              Waits this long after your last message, then sends your messages together as one.
            </T>
          </p>
          <MenuRadioGroup value={String(value)} onValueChange={(next) => onChange(Number(next))}>
            {REPLY_DELAY_CHOICES.map((seconds) => (
              <MenuRadioItem key={seconds} value={String(seconds)} closeOnClick>
                <span className="text-xs">{label(seconds)}</span>
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuGroup>
      </MenuPopup>
    </Menu>
  );
}

/** The time left until `deadline`, as m:ss, updated every second. */
function useCountdown(deadline: number): string {
  const [now, setNow] = useState(() => Date.now());
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- a one-second timer drives the countdown while it shows
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const left = Math.max(0, Math.ceil((deadline - now) / 1000));
  return `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
}

/** Above the composer while messages wait: when they go out, and a way to send them now. */
export function PendingRepliesBar({
  deadline,
  onSendNow,
}: {
  deadline: number;
  onSendNow: () => void;
}) {
  const gt = useGT();
  const left = useCountdown(deadline);
  return (
    <div className="mb-1 flex items-center gap-2 rounded-lg border border-dashed border-border bg-muted/40 px-2.5 py-1.5 text-3xs text-muted-foreground">
      <ClockIcon className="size-3.5 shrink-0" />
      <span className="min-w-0 flex-1 truncate">
        {gt("Gathering your messages · sending in {left}", { left })}
      </span>
      <Button size="xs" variant="outline" onClick={onSendNow}>
        <SendIcon className="size-3" />
        <T>Send now</T>
      </Button>
    </div>
  );
}
