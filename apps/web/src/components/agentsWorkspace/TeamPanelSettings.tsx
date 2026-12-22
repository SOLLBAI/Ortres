import { T, useGT } from "gt-react";
import { ChevronDownIcon, ChevronRightIcon, Trash2Icon } from "lucide-react";
import { useId, type ReactNode } from "react";

import { Button } from "../ui/button";
import { Menu, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "../ui/menu";
import { Switch } from "../ui/switch";
import { DeputyModeMenu } from "./DeputyModeMenu";
import type { ExecutionMode } from "./executionMode";
import { HANDOFF_LIMIT_CHOICES, managerSettings } from "./managerPackage";
import { ReplyDelayMenu } from "./ReplyDelayControls";
import { TeamAccessMenu } from "./TeamAccessMenu";
import type { WorkspaceGroup } from "./types";

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-h-9 items-center justify-between gap-2 px-2">
      <span className="min-w-0 text-xs">{label}</span>
      {children}
    </div>
  );
}

function ToggleRow({
  label,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
}) {
  const id = useId();
  return (
    <div className="flex min-h-9 items-center justify-between gap-2 px-2">
      <label htmlFor={id} className="min-w-0 text-xs">
        {label}
      </label>
      <Switch id={id} checked={checked} disabled={disabled} onCheckedChange={onChange} />
    </div>
  );
}

export interface TeamPanelAccess {
  /** The level every member runs with, or "mixed" while they differ. */
  readonly value: ExecutionMode | "mixed";
  readonly memberCount: number;
  readonly environmentId: string;
  readonly onChange: (mode: ExecutionMode) => void;
}

/**
 * The team settings people change most, in the team panel. Each change applies at once; the rest,
 * with their explanations, are in the settings window that All settings opens.
 */
export function TeamPanelSettings({
  group,
  access,
  disabled = false,
  onChange,
  onOpenAll,
  onDelete,
}: {
  group: WorkspaceGroup;
  access?: TeamPanelAccess | undefined;
  disabled?: boolean;
  onChange: (patch: Partial<WorkspaceGroup>) => void;
  onOpenAll?: (() => void) | undefined;
  onDelete?: (() => void) | undefined;
}) {
  const gt = useGT();
  const settings = managerSettings(group);
  const rounds = gt("Up to {count}", { count: settings.handoffLimit });
  return (
    <div className="space-y-2 px-2 pb-3">
      <div>
        {group.ownerIsUser === true ? (
          <Row label={gt("Manager mode")}>
            <DeputyModeMenu
              inForm
              value={settings.decidePolicy}
              onChange={(decidePolicy) => onChange({ decidePolicy })}
              disabled={disabled}
            />
          </Row>
        ) : null}
        <ToggleRow
          label={gt("Require my approval")}
          checked={settings.requireApproval}
          disabled={disabled}
          onChange={(requireApproval) => onChange({ requireApproval })}
        />
      </div>
      <div className="border-t border-border pt-2">
        {access === undefined ? null : (
          <Row label={gt("Team access")}>
            <TeamAccessMenu inForm {...access} disabled={disabled} />
          </Row>
        )}
        <Row label={gt("Reply after")}>
          <ReplyDelayMenu
            inForm
            value={settings.replyDelaySeconds}
            onChange={(replyDelaySeconds) => onChange({ replyDelaySeconds })}
            disabled={disabled}
          />
        </Row>
        <Row label={gt("Rounds")}>
          <Menu>
            <MenuTrigger
              aria-label={gt("Rounds: {rounds}", { rounds })}
              disabled={disabled}
              render={<Button size="xs" variant="outline" />}
            >
              {rounds}
              <ChevronDownIcon className="size-3 opacity-60" />
            </MenuTrigger>
            <MenuPopup align="end">
              <MenuRadioGroup
                value={String(settings.handoffLimit)}
                onValueChange={(next) => onChange({ handoffLimit: Number(next) })}
              >
                {HANDOFF_LIMIT_CHOICES.map((count) => (
                  <MenuRadioItem key={count} value={String(count)} closeOnClick>
                    <span className="text-xs">{gt("Up to {count}", { count })}</span>
                  </MenuRadioItem>
                ))}
              </MenuRadioGroup>
            </MenuPopup>
          </Menu>
        </Row>
      </div>
      <div className="border-t border-border pt-2">
        <ToggleRow
          label={gt("Each member works in its own git worktree")}
          checked={settings.memberWorktrees}
          disabled={disabled}
          onChange={(memberWorktrees) => onChange({ memberWorktrees })}
        />
        <ToggleRow
          label={gt("Take over when a member stops")}
          checked={settings.takeOverStopped}
          disabled={disabled}
          onChange={(takeOverStopped) => onChange({ takeOverStopped })}
        />
      </div>
      {onOpenAll === undefined ? null : (
        <Button className="w-full" size="sm" variant="outline" onClick={onOpenAll}>
          <T>All settings</T>
          <ChevronRightIcon className="size-3.5" />
        </Button>
      )}
      {onDelete === undefined ? null : (
        <Button className="w-full" size="sm" variant="destructive-outline" onClick={onDelete}>
          <Trash2Icon className="size-3.5" />
          <T>Delete team</T>
        </Button>
      )}
    </div>
  );
}
