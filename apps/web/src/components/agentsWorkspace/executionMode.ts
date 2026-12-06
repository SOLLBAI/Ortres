import type { RuntimeMode } from "@t3tools/contracts";

import type { WorkspaceAgent } from "./types";

/**
 * The runtime mode a member's session runs in. Execution mode is the agent-level setting;
 * runtime mode is what the provider receives, so every session start must go through this map.
 */
export function runtimeModeForExecutionMode(
  executionMode: WorkspaceAgent["executionMode"],
): RuntimeMode {
  switch (executionMode) {
    case "manual":
      return "approval-required";
    case "supervised":
      return "auto-accept-edits";
    case "autonomous":
      return "full-access";
  }
}
