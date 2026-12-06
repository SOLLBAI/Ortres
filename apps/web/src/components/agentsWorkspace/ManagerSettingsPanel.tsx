import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, XIcon } from "lucide-react";

import { cn } from "~/lib/utils";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { DeputyPolicyPicker } from "./DeputyPolicyPicker";
import type { ProviderOption } from "./agentForm";
import { modelLabelForSlug } from "./agentModelLabels";
import {
  HANDOFF_LIMIT_CHOICES,
  MANAGER_BUILT_INS,
  MANAGER_INVOLVEMENT_CHOICES,
  RETRY_STOPPED_CHOICES,
  type ManagerSettings,
} from "./managerPackage";
import { REPLY_DELAY_CHOICES } from "./replyBatching";

const LABEL_CLASS = "text-3xs font-medium uppercase tracking-widest text-muted-foreground";
const GROUP_LABEL_CLASS = "text-2xs font-semibold text-foreground";
const HINT_CLASS = "text-xs leading-relaxed text-muted-foreground";

function Choices<V extends number | string>({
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

function ToggleRow({
  title,
  hint,
  checked,
  onChange,
}: {
  title: string;
  hint: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label className="flex items-start justify-between gap-3">
      <span className="min-w-0">
        <span className="block text-xs font-medium">{title}</span>
        <span className="block text-xs leading-relaxed text-muted-foreground">{hint}</span>
      </span>
      <Switch checked={checked} onCheckedChange={onChange} />
    </label>
  );
}

/**
 * The manager's package: what it always does (in a disclosure), and the settings this team can
 * change, grouped by what they control. Used when creating a team and from the team overview.
 */
export function ManagerSettingsPanel({
  value,
  onChange,
  disabled = false,
  providers = [],
}: {
  value: ManagerSettings;
  onChange: (patch: Partial<ManagerSettings>) => void;
  disabled?: boolean;
  /** The harnesses and models a stopped member can be moved to. */
  providers?: ReadonlyArray<ProviderOption>;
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
    <div className={cn("grid gap-5", disabled && "pointer-events-none opacity-60")}>
      <details className="rounded-lg border border-border bg-muted/30">
        <summary className="cursor-pointer px-2.5 py-2 text-xs font-medium text-muted-foreground">
          <T>What the manager always does</T>
        </summary>
        <ul className="grid gap-1 border-t border-border/60 p-2.5">
          {MANAGER_BUILT_INS.map((rule) => (
            <li key={rule} className="flex items-start gap-1.5 text-xs leading-relaxed">
              <CheckIcon className="mt-0.5 size-3 shrink-0 text-success-foreground" />
              {messages(rule)}
            </li>
          ))}
        </ul>
      </details>

      <section className="grid gap-2">
        <span className={GROUP_LABEL_CLASS}>
          <T>Decisions</T>
        </span>
        <span className={LABEL_CLASS}>
          <T>How much the manager decides before asking you</T>
        </span>
        <DeputyPolicyPicker
          value={value.decidePolicy}
          onChange={(decidePolicy) => onChange({ decidePolicy })}
        />
        <ToggleRow
          title={gt("Require my approval")}
          hint={gt("Plans and workflows wait for you before they are applied.")}
          checked={value.requireApproval}
          onChange={(requireApproval) => onChange({ requireApproval })}
        />
      </section>

      <section className="grid gap-2">
        <span className={GROUP_LABEL_CLASS}>
          <T>Pace</T>
        </span>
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
        <span className={LABEL_CLASS}>
          <T>Wake the manager for queued tasks</T>
        </span>
        <p className={HINT_CLASS}>
          <T>Waking it more often checks results sooner and costs more tokens.</T>
        </p>
        <Choices
          label={gt("Wake the manager for queued tasks")}
          value={value.managerInvolvement}
          options={MANAGER_INVOLVEMENT_CHOICES}
          onChange={(managerInvolvement) => onChange({ managerInvolvement })}
          format={(level) =>
            level === "low"
              ? gt("Only for problems and the end")
              : level === "balanced"
                ? gt("Also for reviews and a low queue")
                : gt("For every reply")
          }
        />
      </section>

      <section className="grid gap-2">
        <span className={GROUP_LABEL_CLASS}>
          <T>When a member stops</T>
        </span>
        <span className={LABEL_CLASS}>
          <T>Tell it to continue</T>
        </span>
        <p className={HINT_CLASS}>
          <T>Then move it to a backup model; only then does the manager take over.</T>
        </p>
        <Choices
          label={gt("Tell it to continue")}
          value={value.retryStopped}
          options={RETRY_STOPPED_CHOICES}
          onChange={(retryStopped) => onChange({ retryStopped })}
          format={(count) =>
            count === 0
              ? gt("Don't continue")
              : gt("{count, plural, one {Continue once} other {Continue {count} times}}", {
                  count,
                })
          }
        />
        <BackupModels
          value={value.backupModels}
          providers={providers}
          onChange={(backupModels) => onChange({ backupModels })}
        />
        <ToggleRow
          title={gt("Take over when a member stops")}
          hint={gt("The manager finishes the work with someone else.")}
          checked={value.takeOverStopped}
          onChange={(takeOverStopped) => onChange({ takeOverStopped })}
        />
      </section>

      <section className="grid gap-2">
        <span className={GROUP_LABEL_CLASS}>
          <T>Code</T>
        </span>
        <ToggleRow
          title={gt("Each member works in its own git worktree")}
          hint={gt("Members never edit the same files at once. Git projects only.")}
          checked={value.memberWorktrees}
          onChange={(memberWorktrees) => onChange({ memberWorktrees })}
        />
      </section>
    </div>
  );
}

/** The models a stopped member is moved to, in order, and a picker to add one. */
function BackupModels({
  value,
  providers,
  onChange,
}: {
  value: ManagerSettings["backupModels"];
  providers: ReadonlyArray<ProviderOption>;
  onChange: (next: ManagerSettings["backupModels"]) => void;
}) {
  const gt = useGT();
  const choices = providers.flatMap((provider) =>
    provider.models
      .filter(
        (model) =>
          !value.some((backup) => backup.instanceId === provider.id && backup.model === model.slug),
      )
      .map((model) => ({
        instanceId: provider.id,
        label: provider.label,
        model: model.slug,
      })),
  );
  return (
    <div className="grid gap-1">
      {value.length === 0 ? null : (
        <ol className="grid gap-1">
          {value.map((backup, index) => (
            <li
              key={`${backup.instanceId}/${backup.model}`}
              className="flex items-center gap-2 rounded-md border border-border px-2 py-1 text-3xs"
            >
              <span className="tabular-nums text-muted-foreground">{index + 1}.</span>
              <span className="min-w-0 flex-1 truncate">
                {backup.label ?? backup.instanceId} ·{" "}
                {modelLabelForSlug(providers, backup.instanceId, backup.model)}
              </span>
              <button
                type="button"
                aria-label={gt("Remove {model}", { model: backup.model })}
                className="text-muted-foreground hover:text-foreground"
                onClick={() => onChange(value.filter((_, at) => at !== index))}
              >
                <XIcon className="size-3" />
              </button>
            </li>
          ))}
        </ol>
      )}
      {choices.length === 0 ? null : (
        <Select
          value={null}
          onValueChange={(picked) => {
            const choice = picked === null ? undefined : choices[Number(picked)];
            if (choice !== undefined) onChange([...value, choice]);
          }}
        >
          <SelectTrigger size="sm" aria-label={gt("Add a backup model")}>
            <SelectValue placeholder={gt("Add a backup model")} />
          </SelectTrigger>
          <SelectPopup>
            {choices.map((choice, index) => (
              <SelectItem key={`${choice.instanceId}/${choice.model}`} value={String(index)}>
                {choice.label} · {modelLabelForSlug(providers, choice.instanceId, choice.model)}
              </SelectItem>
            ))}
          </SelectPopup>
        </Select>
      )}
    </div>
  );
}
