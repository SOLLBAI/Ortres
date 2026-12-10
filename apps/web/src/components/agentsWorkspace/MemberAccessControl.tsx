import type { RuntimeMode } from "@ortres/contracts";
import { useMessages } from "gt-react";

import { useManagedPolicy } from "~/state/managedPolicy";
import { ComposerFooterModeControls } from "../chat/ComposerFooterControls";
import { resolveRuntimeModeOptions } from "../chat/runtimeModeConfig";
import {
  resolveExecutionMode,
  runtimeModeForExecutionMode,
  type ExecutionMode,
} from "./executionMode";
import type { WorkspaceAgent, WorkspaceGroup } from "./types";
import { executionModeOptions } from "./workspaceData";

/**
 * A member's access level drawn like the chat composer's permissions chip ("Full access" under
 * the composer). It shows the level the member runs with; picking one sets it on the member,
 * which stops it following the team default (that choice stays in member settings).
 */
export function MemberAccessControl({
  agent,
  group,
  environmentId,
  disabled,
  onChange,
}: {
  readonly agent: Pick<WorkspaceAgent, "executionMode" | "followsTeamAccess">;
  readonly group: Pick<WorkspaceGroup, "defaultExecutionMode"> | null;
  readonly environmentId: string;
  readonly disabled: boolean;
  readonly onChange: (patch: { executionMode: ExecutionMode; followsTeamAccess: boolean }) => void;
}) {
  const messages = useMessages();
  const managedPolicy = useManagedPolicy(environmentId as never);
  const options = resolveRuntimeModeOptions(
    executionModeOptions.map((mode) => runtimeModeForExecutionMode(mode)),
    managedPolicy,
    messages,
  );
  const current = runtimeModeForExecutionMode(resolveExecutionMode(agent, group));
  return (
    <ComposerFooterModeControls
      runtimeMode={current}
      runtimeModeOptions={options}
      size="xs"
      hidden={disabled}
      onRuntimeModeChange={(mode: RuntimeMode) => {
        const executionMode = executionModeOptions.find(
          (candidate) => runtimeModeForExecutionMode(candidate) === mode,
        );
        if (executionMode !== undefined) onChange({ executionMode, followsTeamAccess: false });
      }}
    />
  );
}
