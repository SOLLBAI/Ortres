import type { EnvironmentId } from "@t3tools/contracts";
import { T, useGT, useMessages } from "gt-react";
import { ChevronDownIcon, LockIcon, ShieldQuestionIcon, CheckIcon } from "lucide-react";
import { useRef, useState } from "react";

import { useManagedPolicy } from "~/state/managedPolicy";
import { cn } from "~/lib/utils";
import { runtimeModeConfig, runtimeModeDenial } from "../chat/runtimeModeConfig";
import { Button } from "../ui/button";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Menu, MenuItem, MenuItemLabel, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { runtimeModeForExecutionMode, type ExecutionMode } from "./executionMode";
import { executionModeOptions } from "./workspaceData";

/**
 * Compact access-mode switch for a team (applies to every member) and for one member's session.
 * It mirrors the single-agent chat's permissions menu: the same labels, description and managed
 * policy caps. Picking Full access asks first; a running member only sees "Applies after this
 * turn" because its next turn is what starts in the chosen mode.
 */
export function AccessModeMenu({
  scope,
  mode,
  selected,
  teamMode,
  memberName,
  memberCount,
  environmentId,
  onChange,
  onUseTeam,
  disabled = false,
  running = false,
  className,
}: {
  /** Whether the pick applies to one member's session or to every member of a team. */
  scope: "member" | "team";
  /** The mode the surface currently resolves to, or `mixed` for a team whose members differ. */
  mode: ExecutionMode | "mixed";
  /** What the menu checks: `team` for a member that follows the team, `mixed`, or its own mode. */
  selected: ExecutionMode | "team" | "mixed";
  teamMode?: ExecutionMode | undefined;
  memberName?: string | undefined;
  memberCount?: number | undefined;
  environmentId?: string | undefined;
  onChange: (mode: ExecutionMode) => void;
  /** Provided only in a member session: returns the member to its team's value. */
  onUseTeam?: (() => void) | undefined;
  disabled?: boolean;
  running?: boolean;
  className?: string;
}) {
  const gt = useGT();
  const messages = useMessages();
  const policy = useManagedPolicy(environmentId as EnvironmentId | undefined);
  const [confirming, setConfirming] = useState(false);
  const cancelRef = useRef<HTMLButtonElement>(null);

  const shown =
    mode === "mixed"
      ? { label: gt("Mixed"), icon: ShieldQuestionIcon }
      : {
          label: messages(runtimeModeConfig[runtimeModeForExecutionMode(mode)].label),
          icon: runtimeModeConfig[runtimeModeForExecutionMode(mode)].icon,
        };
  const Icon = shown.icon;

  const pick = (next: ExecutionMode) => {
    if (next === "autonomous" && mode !== "autonomous") {
      setConfirming(true);
      return;
    }
    onChange(next);
  };

  const confirmation =
    scope === "team"
      ? {
          title: gt("Allow full access for this team?"),
          description: gt(
            "All {count, plural, one {{count} member} other {{count} members}} of this team can run commands and edit files without asking.",
            { count: memberCount ?? 1 },
          ),
        }
      : {
          title: gt("Allow full access for {name}?", { name: memberName ?? "" }),
          description: gt("@{name} can run commands and edit files without asking.", {
            name: memberName ?? "",
          }),
        };

  return (
    <span className={cn("inline-flex min-w-0 items-center gap-2", className)}>
      <Menu>
        <MenuTrigger
          aria-label={gt("Access mode: {mode}", { mode: shown.label })}
          disabled={disabled}
          render={<Button size="xs" variant="ghost" />}
        >
          <Icon className="size-3" />
          <span className="min-w-0 max-w-40 truncate">
            {selected === "team" && teamMode !== undefined
              ? gt("Team: {mode}", {
                  mode: messages(runtimeModeConfig[runtimeModeForExecutionMode(teamMode)].label),
                })
              : shown.label}
          </span>
          <ChevronDownIcon className="size-3 shrink-0 opacity-60" />
        </MenuTrigger>
        <MenuPopup align="end" side="top" className="w-72">
          {onUseTeam === undefined ? null : (
            <>
              <MenuItem disabled={disabled} onClick={onUseTeam}>
                <MenuItemLabel>
                  <T>Use team setting</T>
                </MenuItemLabel>
                {selected === "team" ? <CheckIcon className="size-3.5" /> : null}
              </MenuItem>
              <MenuSeparator />
            </>
          )}
          {executionModeOptions.map((option) => {
            const config = runtimeModeConfig[runtimeModeForExecutionMode(option)];
            const OptionIcon = config.icon;
            const denial = runtimeModeDenial(policy, runtimeModeForExecutionMode(option));
            const checked = selected === option;
            return (
              <MenuItem
                key={option}
                data-checked={checked}
                disabled={disabled || denial !== undefined}
                onClick={() => pick(option)}
              >
                <OptionIcon className="size-3.5" />
                <span className="grid min-w-0 flex-1 text-left">
                  <MenuItemLabel>{messages(config.label)}</MenuItemLabel>
                  <span className="block text-3xs leading-relaxed text-muted-foreground">
                    {denial ?? messages(config.description)}
                  </span>
                </span>
                {checked ? <CheckIcon className="size-3.5" /> : null}
              </MenuItem>
            );
          })}
        </MenuPopup>
      </Menu>
      {running ? (
        <span className="shrink-0 text-4xs text-muted-foreground">
          <T>Applies after this turn</T>
        </span>
      ) : null}
      <AlertDialog open={confirming} onOpenChange={setConfirming}>
        <AlertDialogPopup initialFocus={cancelRef}>
          <AlertDialogHeader>
            <AlertDialogTitle>{confirmation.title}</AlertDialogTitle>
            <AlertDialogDescription>{confirmation.description}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose ref={cancelRef} render={<Button variant="outline" />}>
              <T>Cancel</T>
            </AlertDialogClose>
            <Button
              onClick={() => {
                setConfirming(false);
                onChange("autonomous");
              }}
            >
              <LockIcon className="size-3.5" />
              <T>Allow full access</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </span>
  );
}
