import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import type { EnvironmentId } from "@ortres/contracts";
import { useGT } from "gt-react";

import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import { useAgentProfiles } from "../chat/useAgentProfiles";
import { toastManager } from "../ui/toast";
import { linkedAgentProfile, linkedProfileUpdateFields } from "./agentProfileLink";
import type { WorkspaceAgent } from "./types";

/** The agent fields its profile carries; other edits leave the profile alone. */
const PROFILE_FIELDS = [
  "name",
  "role",
  "description",
  "instructions",
  "model",
  "providerInstanceId",
] as const satisfies ReadonlyArray<keyof WorkspaceAgent>;

/**
 * Saves a lone agent's edit into its linked profile, so its sessions follow the agent: the
 * server reads the profile at every turn.
 */
export function useSyncAgentProfile(environmentId: EnvironmentId) {
  const gt = useGT();
  const profiles = useAgentProfiles(environmentId);
  const update = useAtomCommand(serverEnvironment.updateAgentProfile, {
    label: "agent profile sync",
  });
  return async (agent: WorkspaceAgent, patch: Partial<WorkspaceAgent>) => {
    if (agent.groupId !== null || profiles === null) return;
    if (!PROFILE_FIELDS.some((field) => field in patch)) return;
    const next = { ...agent, ...patch };
    const linked = linkedAgentProfile(next, profiles);
    if (linked === undefined) return;
    const result = await update({
      environmentId,
      input: {
        ...linkedProfileUpdateFields(next, linked),
        id: linked.id,
        expectedRevision: linked.revision,
      },
    });
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      toastManager.add({
        type: "error",
        title: gt("Could not update {name}'s sessions", { name: next.name }),
        description: String(squashAtomCommandFailure(result)),
      });
    }
  };
}
