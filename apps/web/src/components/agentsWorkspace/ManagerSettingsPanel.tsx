import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, ChevronsUpDownIcon, XIcon } from "lucide-react";
import { type ReactNode, useState } from "react";

import { cn } from "~/lib/utils";
import { useManagedPolicy } from "~/state/managedPolicy";
import { Button } from "../ui/button";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "../ui/alert-dialog";
import { runtimeModeConfig, runtimeModeDenial } from "../chat/runtimeModeConfig";
import { runtimeModeForExecutionMode } from "./executionMode";
import { executionModeOptions } from "./workspaceData";
import {
  Combobox,
  ComboboxEmpty,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
  ComboboxSearchInput,
  ComboboxTrigger,
} from "../ui/combobox";
import { Switch } from "../ui/switch";
import { DeputyPolicyPicker } from "./DeputyPolicyPicker";
import { SettingsGroup } from "./SettingsGroup";
import type { ProviderOption } from "./agentForm";
import { modelLabelForSlug } from "./agentModelLabels";
import {
  HANDOFF_LIMIT_CHOICES,
  MANAGER_BUILT_INS,
  MANAGER_DEFAULTS,
  MANAGER_INVOLVEMENT_CHOICES,
  MANAGER_WAKE_DELAY_CHOICES,
  RETRY_STOPPED_CHOICES,
  plansPatch,
  plansPolicy,
  type ManagerSettings,
} from "./managerPackage";
import { REPLY_DELAY_CHOICES } from "./replyBatching";

const LABEL_CLASS = "text-xs font-medium text-foreground";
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
            "rounded-md border px-2.5 py-1.5 text-xs transition-colors",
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

function Field({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="grid gap-2">
      <span className={LABEL_CLASS}>{label}</span>
      {hint === undefined ? null : <p className={HINT_CLASS}>{hint}</p>}
      {children}
    </div>
  );
}

export type ManagerSettingsSection = "decisions" | "access" | "pace" | "stopped" | "code";

/**
 * The manager's package: what it always does (in a disclosure), and the settings this team can
 * change, grouped by what they control. Used when creating a team and from the team window.
 */
export function ManagerSettingsPanel({
  value,
  onChange,
  disabled = false,
  providers = [],
  environmentId,
  followingMembers = 0,
  onApplyAccessToAll,
  section,
}: {
  value: ManagerSettings;
  onChange: (patch: Partial<ManagerSettings>) => void;
  disabled?: boolean;
  /** The harnesses and models a stopped member can be moved to. */
  providers?: ReadonlyArray<ProviderOption>;
  /** Managed policy caps the team access choices, as in the composer. */
  environmentId?: string | undefined;
  /** Members following the team default, for the apply-to-all count. */
  followingMembers?: number;
  /** Marks every following member explicit at the team default. */
  onApplyAccessToAll?: (() => void) | undefined;
  /** Show only this group, as one rail item of the team settings window. */
  section?: ManagerSettingsSection | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const managedPolicy = useManagedPolicy(environmentId as never);
  const shows = (id: ManagerSettingsSection) => section === undefined || section === id;
  const delayLabel = (seconds: number) =>
    seconds === 0
      ? gt("Right away")
      : seconds < 60
        ? gt("{count} sec", { count: seconds })
        : gt("{count} min", { count: seconds / 60 });
  const changed = (...keys: ReadonlyArray<keyof ManagerSettings>) =>
    keys.some((key) => JSON.stringify(value[key]) !== JSON.stringify(MANAGER_DEFAULTS[key]))
      ? { label: gt("Changed") }
      : undefined;
  return (
    <div className={cn("grid gap-3", disabled && "pointer-events-none opacity-60")}>
      {shows("decisions") ? (
        <SettingsGroup title={gt("Decisions")} hint={gt("How far the manager goes on its own.")}>
          <Field label={gt("How much the manager decides before asking you")}>
            <DeputyPolicyPicker
              value={plansPolicy(value)}
              onChange={(policy) => onChange(plansPatch(policy))}
            />
          </Field>
        </SettingsGroup>
      ) : null}

      {shows("access") ? (
        <SettingsGroup
          title={gt("Access")}
          hint={gt(
            "How much members may do on their own. Members with their own access keep it; new members start from the team default.",
          )}
        >
          <Field label={gt("Team default access")}>
            <Choices
              label={gt("Team default access")}
              value={value.defaultExecutionMode ?? "supervised"}
              options={executionModeOptions}
              onChange={(mode) => onChange({ defaultExecutionMode: mode })}
              format={(mode) =>
                messages(runtimeModeConfig[runtimeModeForExecutionMode(mode)].label)
              }
            />
            {executionModeOptions
              .filter(
                (mode) =>
                  runtimeModeDenial(managedPolicy, runtimeModeForExecutionMode(mode)) !== undefined,
              )
              .map((mode) => (
                <span key={mode} className="text-3xs text-muted-foreground">
                  {runtimeModeDenial(managedPolicy, runtimeModeForExecutionMode(mode), messages)}
                </span>
              ))}
          </Field>
          {onApplyAccessToAll === undefined ||
          value.defaultExecutionMode === null ? null : value.defaultExecutionMode ===
            "autonomous" ? (
            <AlertDialog>
              <AlertDialogTrigger
                render={
                  <Button
                    size="xs"
                    variant="outline"
                    disabled={disabled || followingMembers === 0}
                  />
                }
              >
                {gt("Apply full access to {count} members", { count: followingMembers })}
              </AlertDialogTrigger>
              <AlertDialogContent>
                <AlertDialogHeader>
                  <AlertDialogTitle>
                    {gt("Give full access to {count} members?", { count: followingMembers })}
                  </AlertDialogTitle>
                  <AlertDialogDescription>
                    {gt(
                      "Full access lets commands and edits run without prompts. It applies to the {count} members following the team default; members with their own access keep it.",
                      { count: followingMembers },
                    )}
                  </AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                  <AlertDialogClose render={<Button size="sm" variant="ghost-muted" />}>
                    <T>Cancel</T>
                  </AlertDialogClose>
                  <AlertDialogClose render={<Button size="sm" />} onClick={onApplyAccessToAll}>
                    <T>Apply to all</T>
                  </AlertDialogClose>
                </AlertDialogFooter>
              </AlertDialogContent>
            </AlertDialog>
          ) : (
            <Button
              size="xs"
              variant="outline"
              disabled={disabled || followingMembers === 0}
              onClick={onApplyAccessToAll}
            >
              {gt("Apply to {count} members following the team", { count: followingMembers })}
            </Button>
          )}
        </SettingsGroup>
      ) : null}

      {shows("pace") ? (
        <SettingsGroup
          title={gt("Pace")}
          collapsible={section === undefined}
          status={changed(
            "replyDelaySeconds",
            "handoffLimit",
            "managerWakeDelaySeconds",
            "managerInvolvement",
          )}
          hint={gt("How fast the team answers and how much it does per message.")}
        >
          <Field
            label={gt("Reply after your last message")}
            hint={gt(
              "Waiting lets you send several messages in a row; the team gets them together as one. Right away answers each message as it arrives.",
            )}
          >
            <Choices
              label={gt("Reply after your last message")}
              value={value.replyDelaySeconds}
              options={REPLY_DELAY_CHOICES}
              onChange={(replyDelaySeconds) => onChange({ replyDelaySeconds })}
              format={delayLabel}
            />
          </Field>
          <Field
            label={gt("Times work is passed on")}
            hint={gt(
              "How many times members may pass work on to each other for one message of yours. After that the team stops and reports back.",
            )}
          >
            <Choices
              label={gt("Times work is passed on")}
              value={value.handoffLimit}
              options={HANDOFF_LIMIT_CHOICES}
              onChange={(handoffLimit) => onChange({ handoffLimit })}
              format={(count) => gt("Up to {count}", { count })}
            />
          </Field>
          <Field
            label={gt("Tell the manager about replies")}
            hint={gt(
              "While other members still work, replies that come in within this wait reach the manager together. Right away tells it about each reply as it comes in. The last reply always reaches it right away.",
            )}
          >
            <Choices
              label={gt("Tell the manager about replies")}
              value={value.managerWakeDelaySeconds}
              options={MANAGER_WAKE_DELAY_CHOICES}
              onChange={(managerWakeDelaySeconds) => onChange({ managerWakeDelaySeconds })}
              format={delayLabel}
            />
          </Field>
          <Field
            label={gt("When the manager checks waiting tasks")}
            hint={gt("Checking more often finds results sooner and costs more.")}
          >
            <Choices
              label={gt("When the manager checks waiting tasks")}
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
          </Field>
        </SettingsGroup>
      ) : null}

      {shows("stopped") ? (
        <SettingsGroup
          title={gt("When a member stops")}
          collapsible={section === undefined}
          status={changed("retryStopped", "backupModels", "takeOverStopped")}
          hint={gt(
            "In order: tell it to continue, move it to a backup model, then let the manager take over.",
          )}
        >
          <Field label={gt("Tell it to continue")}>
            <Choices
              label={gt("Tell it to continue")}
              value={value.retryStopped}
              options={RETRY_STOPPED_CHOICES}
              onChange={(retryStopped) => onChange({ retryStopped })}
              format={(count) =>
                count === 0
                  ? gt("Off")
                  : gt("{count, plural, one {Once} other {{count} times}}", { count })
              }
            />
          </Field>
          <Field label={gt("Backup models")}>
            <BackupModels
              value={value.backupModels}
              providers={providers}
              onChange={(backupModels) => onChange({ backupModels })}
            />
          </Field>
          <ToggleRow
            title={gt("Take over when a member stops")}
            hint={gt("The manager finishes the work with someone else.")}
            checked={value.takeOverStopped}
            onChange={(takeOverStopped) => onChange({ takeOverStopped })}
          />
        </SettingsGroup>
      ) : null}

      {shows("code") ? (
        <SettingsGroup title={gt("Code")} hint={gt("How members share the project's files.")}>
          <ToggleRow
            title={gt("Each member works in its own copy of the project")}
            hint={gt(
              "Off: the members who lead the team work directly in the project folder; other members still get their own copy, unless the manager says a review, question or research needs none. Git projects only.",
            )}
            checked={value.memberWorktrees}
            onChange={(memberWorktrees) => onChange({ memberWorktrees })}
          />
          <ToggleRow
            title={gt("New session for each handed-out task")}
            hint={gt("A member's context does not pile up across tasks.")}
            checked={value.newSessionPerTask}
            onChange={(newSessionPerTask) => onChange({ newSessionPerTask })}
          />
        </SettingsGroup>
      ) : null}
      {shows("decisions") ? (
        <details className="group rounded-xl border border-dashed border-border">
          <summary className="cursor-pointer rounded-xl px-3.5 py-2.5 text-xs font-medium text-muted-foreground hover:bg-muted/40">
            <T>What the manager always does</T>
          </summary>
          <ul className="grid gap-1.5 px-3.5 pb-3">
            {MANAGER_BUILT_INS.map((rule) => (
              <li key={rule} className="flex items-start gap-1.5 text-xs leading-relaxed">
                <CheckIcon className="mt-0.5 size-3 shrink-0 text-success-foreground" />
                {messages(rule)}
              </li>
            ))}
          </ul>
        </details>
      ) : null}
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
  const [query, setQuery] = useState("");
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
  const choiceKey = (choice: (typeof choices)[number]) => `${choice.instanceId}/${choice.model}`;
  const choiceLabel = (choice: (typeof choices)[number]) =>
    `${choice.label} · ${modelLabelForSlug(providers, choice.instanceId, choice.model)}`;
  const needle = query.trim().toLowerCase();
  const keys = choices.map(choiceKey);
  const filteredKeys = needle
    ? keys.filter((key, index) => {
        const choice = choices[index]!;
        return `${key} ${choiceLabel(choice)}`.toLowerCase().includes(needle);
      })
    : keys;
  const byKey = new Map(choices.map((choice) => [choiceKey(choice), choice]));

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
        <Combobox
          items={keys}
          filteredItems={filteredKeys}
          autoHighlight
          itemToStringLabel={(key) => {
            const choice = byKey.get(key);
            return choice === undefined ? key : choiceLabel(choice);
          }}
          value={null}
          onOpenChange={(open) => {
            if (!open) setQuery("");
          }}
          onValueChange={(picked) => {
            const choice = picked === null ? undefined : byKey.get(picked);
            if (choice !== undefined) onChange([...value, choice]);
          }}
        >
          <ComboboxTrigger
            render={
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="w-full min-w-0 justify-between [contain:inline-size]"
                aria-label={gt("Add a backup model")}
              />
            }
          >
            <span className="min-w-0 truncate text-muted-foreground">
              {gt("Add a backup model")}
            </span>
            <ChevronsUpDownIcon className="opacity-60" />
          </ComboboxTrigger>
          <ComboboxPopup align="start">
            <ComboboxSearchInput
              aria-label={gt("Search models")}
              placeholder={gt("Search models")}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
            <ComboboxEmpty>
              <T>No matching models.</T>
            </ComboboxEmpty>
            <ComboboxList>
              {(key: string) => {
                const choice = byKey.get(key);
                if (choice === undefined) return null;
                return (
                  <ComboboxItem key={key} value={key}>
                    <span className="min-w-0 flex-1 truncate">{choiceLabel(choice)}</span>
                  </ComboboxItem>
                );
              }}
            </ComboboxList>
          </ComboboxPopup>
        </Combobox>
      )}
    </div>
  );
}
