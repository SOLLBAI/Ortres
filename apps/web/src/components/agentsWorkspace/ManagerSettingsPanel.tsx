import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, LockIcon } from "lucide-react";

import { cn } from "~/lib/utils";
import { Switch } from "../ui/switch";
import { DeputyPolicyPicker } from "./DeputyPolicyPicker";
import { HANDOFF_LIMIT_CHOICES, MANAGER_BUILT_INS, type ManagerSettings } from "./managerPackage";
import { REPLY_DELAY_CHOICES } from "./replyBatching";

const LABEL_CLASS = "text-3xs font-medium uppercase tracking-widest text-muted-foreground";

function Choices<V extends number>({
  label,
  value,
  options,
  onChange,
  format,
}: {
  label: string;
  value: V;
  options: ReadonlyArray<V>;
  onChange: (value: V) => void;
  format: (value: V) => string;
}) {
  return (
    <div role="radiogroup" aria-label={label} className="flex flex-wrap gap-1">
      {options.map((option) => (
        <button
          key={option}
          type="button"
          role="radio"
          aria-checked={value === option}
          className={cn(
            "rounded-md border px-2.5 py-1 text-3xs transition-colors",
            value === option
              ? "border-primary/60 bg-primary/5 font-medium text-foreground"
              : "border-border text-muted-foreground hover:bg-muted/50",
          )}
          onClick={() => onChange(option)}
        >
          {format(option)}
        </button>
      ))}
    </div>
  );
}

/**
 * The manager's package: what it always does (read-only), and the settings this team can change.
 * Used when creating a team and from the team overview.
 */
export function ManagerSettingsPanel({
  value,
  onChange,
  disabled = false,
}: {
  value: ManagerSettings;
  onChange: (patch: Partial<ManagerSettings>) => void;
  disabled?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const delayLabel = (seconds: number) =>
    seconds === 0
      ? gt("Right away")
      : seconds < 60
        ? gt("{count} sec", { count: seconds })
        : gt("{count} min", { count: seconds / 60 });
  return (
    <div className={cn("grid gap-4", disabled && "pointer-events-none opacity-60")}>
      <section className="grid gap-1.5">
        <span className={cn(LABEL_CLASS, "flex items-center gap-1")}>
          <LockIcon className="size-3" />
          <T>Built in</T>
        </span>
        <ul className="grid gap-1 rounded-lg border border-border bg-muted/30 p-2.5">
          {MANAGER_BUILT_INS.map((rule) => (
            <li key={rule} className="flex items-start gap-1.5 text-3xs leading-relaxed">
              <CheckIcon className="mt-0.5 size-3 shrink-0 text-success-foreground" />
              {messages(rule)}
            </li>
          ))}
        </ul>
      </section>

      <section className="grid gap-1.5">
        <span className={LABEL_CLASS}>
          <T>How much it decides before asking you</T>
        </span>
        <DeputyPolicyPicker
          value={value.decidePolicy}
          onChange={(decidePolicy) => onChange({ decidePolicy })}
        />
      </section>

      <section className="grid gap-1.5">
        <span className={LABEL_CLASS}>
          <T>Reply after your last message</T>
        </span>
        <Choices
          label={gt("Reply after your last message")}
          value={value.replyDelaySeconds}
          options={REPLY_DELAY_CHOICES}
          onChange={(replyDelaySeconds) => onChange({ replyDelaySeconds })}
          format={delayLabel}
        />
      </section>

      <section className="grid gap-1.5">
        <span className={LABEL_CLASS}>
          <T>Hand-offs per message</T>
        </span>
        <Choices
          label={gt("Hand-offs per message")}
          value={value.handoffLimit}
          options={HANDOFF_LIMIT_CHOICES}
          onChange={(handoffLimit) => onChange({ handoffLimit })}
          format={(count) => gt("Up to {count}", { count })}
        />
      </section>

      <label className="flex items-start justify-between gap-3">
        <span className="min-w-0">
          <span className="block text-xs font-medium">
            <T>Take over when a member stops</T>
          </span>
          <span className="block text-3xs leading-relaxed text-muted-foreground">
            <T>
              If a member runs out of quota or is cancelled, the manager gets what it did so far and
              hands the rest to someone else.
            </T>
          </span>
        </span>
        <Switch
          checked={value.takeOverStopped}
          onCheckedChange={(takeOverStopped) => onChange({ takeOverStopped })}
        />
      </label>
    </div>
  );
}
