import { T, useGT, useMessages } from "gt-react";
import { ChevronDownIcon } from "lucide-react";

import { requestConfirmDialog } from "~/confirmDialog";
import { useManagedPolicy } from "~/state/managedPolicy";
import { resolveRuntimeModeOptions } from "../chat/runtimeModeConfig";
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
import { runtimeModeForExecutionMode, type ExecutionMode } from "./executionMode";
import { executionModeOptions } from "./workspaceData";

/**
 * The team's access level, under the team chat next to the project picker. A pick sets it for
 * every member of this team (and as the team default for members added later); a change reaches
 * each member on its next turn. Full access asks first.
 */
export function TeamAccessMenu({
  value,
  memberCount,
  environmentId,
  onChange,
  disabled = false,
  inForm = false,
}: {
  /** The level every member runs with, or "mixed" while they differ. */
  value: ExecutionMode | "mixed";
  memberCount: number;
  environmentId: string;
  onChange: (mode: ExecutionMode) => void;
  disabled?: boolean;
  /** Sits beside its own label in a settings list, instead of under the chat. */
  inForm?: boolean;
}) {
  const gt = useGT();
  const messages = useMessages();
  const managedPolicy = useManagedPolicy(environmentId as never);
  const options = resolveRuntimeModeOptions(
    executionModeOptions.map((mode) => runtimeModeForExecutionMode(mode)),
    managedPolicy,
    messages,
  ).map((option, index) => ({ ...option, executionMode: executionModeOptions[index]! }));
  const current =
    value === "mixed" ? null : (options.find((option) => option.executionMode === value) ?? null);
  const label = current?.label ?? gt("Mixed access");
  const Icon = current?.icon;
  const pick = (mode: ExecutionMode) => {
    if (mode === value) return;
    if (mode !== "autonomous") {
      onChange(mode);
      return;
    }
    const confirmation = requestConfirmDialog(
      gt("All {count} members of this team can run commands and edit files without asking.", {
        count: memberCount,
      }),
      { variant: "destructive", initialFocus: "cancel" },
    );
    if (confirmation === undefined) return;
    void confirmation.then((confirmed) => {
      if (confirmed) onChange(mode);
    });
  };
  return (
    <Menu>
      <MenuTrigger
        aria-label={gt("Team access: {mode}", { mode: label })}
        disabled={disabled}
        render={<Button size="xs" variant={inForm ? "outline" : "ghost"} />}
      >
        {Icon === undefined ? null : <Icon aria-hidden="true" className="size-3" />}
        {inForm ? null : (
          <span className="text-muted-foreground">
            <T>Access:</T>
          </span>
        )}
        {label}
        <ChevronDownIcon className="size-3 opacity-60" />
      </MenuTrigger>
      <MenuPopup align={inForm ? "end" : "start"} side={inForm ? "bottom" : "top"} className="w-72">
        <MenuGroup>
          <MenuGroupLabel>{gt("Access for every member of this team")}</MenuGroupLabel>
          <MenuRadioGroup value={value} onValueChange={(next) => pick(next as ExecutionMode)}>
            {options.map((option) => (
              <MenuRadioItem
                key={option.executionMode}
                value={option.executionMode}
                disabled={option.disabledReason !== undefined}
                closeOnClick
              >
                <span className="block text-xs font-medium">{option.label}</span>
                <span className="block text-3xs leading-relaxed text-muted-foreground">
                  {option.disabledReason ?? option.description}
                </span>
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
          <p className="px-2 pb-1.5 text-3xs text-muted-foreground">
            {gt("A member that is working switches after its current turn.")}
          </p>
        </MenuGroup>
      </MenuPopup>
    </Menu>
  );
}
