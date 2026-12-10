import type { RuntimeMode } from "@ortres/contracts";
import { useGT, useMessages } from "gt-react";

import { useManagedPolicy } from "~/state/managedPolicy";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { resolveRuntimeModeOptions, runtimeModeConfig } from "../chat/runtimeModeConfig";
import {
  resolveExecutionMode,
  runtimeModeForExecutionMode,
  type ExecutionMode,
} from "./executionMode";
import { executionModeOptions } from "./workspaceData";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";

const TEAM_DEFAULT = "__team_default__";

/**
 * The access level picker ("Approval required" / "Auto-accept edits" / "Full access", the labels
 * the composer shows). Managed policy caps the choice the same way as in the composer. With a
 * team default, "Team default" follows it; without one the member's own value stands.
 */
export function AccessLevelPicker({
  agent,
  group,
  environmentId,
  disabled = false,
  onChange,
}: {
  readonly agent: Pick<WorkspaceAgent, "executionMode" | "followsTeamAccess">;
  readonly group?: Pick<WorkspaceGroup, "defaultExecutionMode"> | null;
  readonly environmentId?: string | undefined;
  readonly disabled?: boolean;
  readonly onChange: (patch: { executionMode: ExecutionMode; followsTeamAccess: boolean }) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const managedPolicy = useManagedPolicy(environmentId as never);
  const teamDefault = group?.defaultExecutionMode;
  const resolved = resolveExecutionMode(agent, group);
  const current: RuntimeMode = runtimeModeForExecutionMode(resolved);
  const options = resolveRuntimeModeOptions(
    executionModeOptions.map((mode) => runtimeModeForExecutionMode(mode)),
    managedPolicy,
    messages,
  );
  const following = agent.followsTeamAccess === true && teamDefault !== undefined;
  const label = following
    ? gt("Team default ({label})", {
        label: messages(runtimeModeConfig[runtimeModeForExecutionMode(teamDefault)].label),
      })
    : messages(runtimeModeConfig[current].label);
  return (
    <Select
      value={following ? TEAM_DEFAULT : agent.executionMode}
      disabled={disabled}
      onValueChange={(value) => {
        if (value === null) return;
        if (value === TEAM_DEFAULT) {
          onChange({ executionMode: agent.executionMode, followsTeamAccess: true });
          return;
        }
        onChange({
          executionMode: value as ExecutionMode,
          followsTeamAccess: false,
        });
      }}
    >
      <SelectTrigger size="sm" aria-label={gt("Access level")}>
        <SelectValue>{label}</SelectValue>
      </SelectTrigger>
      <SelectPopup>
        {teamDefault === undefined ? null : (
          <SelectItem value={TEAM_DEFAULT}>
            {gt("Team default ({label})", {
              label: messages(runtimeModeConfig[runtimeModeForExecutionMode(teamDefault)].label),
            })}
          </SelectItem>
        )}
        {options.map((option) => {
          const mode = executionModeOptions.find(
            (candidate) => runtimeModeForExecutionMode(candidate) === option.mode,
          );
          if (mode === undefined) return null;
          return (
            <SelectItem key={mode} value={mode} disabled={option.disabledReason !== undefined}>
              {option.label}
              {option.disabledReason === undefined ? null : ` (${option.disabledReason})`}
            </SelectItem>
          );
        })}
      </SelectPopup>
    </Select>
  );
}
