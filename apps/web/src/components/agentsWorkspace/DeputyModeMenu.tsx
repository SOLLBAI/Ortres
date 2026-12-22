import { T, useGT } from "gt-react";
import { ChevronDownIcon, ShieldIcon } from "lucide-react";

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
import { useDeputyPolicyOptions } from "./DeputyPolicyPicker";
import type { DeputyDecisionPolicy } from "./types";

/**
 * The deputy's mode, under the team chat like a chat composer's mode switch: how much it decides
 * before asking you. A change reaches the deputy's session with the next message.
 */
export function DeputyModeMenu({
  value,
  onChange,
  disabled = false,
  inForm = false,
}: {
  value: DeputyDecisionPolicy;
  onChange: (policy: DeputyDecisionPolicy) => void;
  disabled?: boolean;
  /** Sits beside its own label in a settings list, instead of under the chat. */
  inForm?: boolean;
}) {
  const gt = useGT();
  const options = useDeputyPolicyOptions();
  const current = options.find((option) => option.value === value) ?? options[1];
  return (
    <Menu>
      <MenuTrigger
        aria-label={gt("Manager mode: {mode}", { mode: current.label })}
        disabled={disabled}
        render={<Button size="xs" variant={inForm ? "outline" : "ghost"} />}
      >
        {inForm ? null : (
          <>
            <ShieldIcon className="size-3" />
            <span className="text-muted-foreground">
              <T>Manager:</T>
            </span>
          </>
        )}
        {current.label}
        <ChevronDownIcon className="size-3 opacity-60" />
      </MenuTrigger>
      <MenuPopup align={inForm ? "end" : "start"} side={inForm ? "bottom" : "top"} className="w-72">
        <MenuGroup>
          <MenuGroupLabel>{gt("Manager mode")}</MenuGroupLabel>
          <MenuRadioGroup
            value={value}
            onValueChange={(next) => onChange(next as DeputyDecisionPolicy)}
          >
            {options.map((option) => (
              <MenuRadioItem key={option.value} value={option.value} closeOnClick>
                <span className="block text-xs font-medium">{option.label}</span>
                <span className="block text-3xs leading-relaxed text-muted-foreground">
                  {option.hint}
                </span>
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuGroup>
      </MenuPopup>
    </Menu>
  );
}
