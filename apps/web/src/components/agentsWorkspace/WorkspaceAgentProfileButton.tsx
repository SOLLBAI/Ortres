import { useAtomValue } from "@effect/atom-react";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";
import type { EnvironmentId } from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import { UserRoundCogIcon } from "lucide-react";
import { useState } from "react";

import { useEnvironmentQuery } from "../../state/query";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { toastManager } from "../ui/toast";
import {
  linkedAgentProfile,
  linkedProfileUpdateFields,
  workspaceAgentProfileFields,
} from "./agentProfileLink";
import type { WorkspaceAgent } from "./types";

export function WorkspaceAgentProfileButton({
  agent,
  environmentId,
  onLinked,
}: {
  agent: WorkspaceAgent;
  environmentId: EnvironmentId;
  onLinked: (profileId: string) => void;
}) {
  const gt = useGT();
  const profilesQuery = useEnvironmentQuery(
    serverEnvironment.agentProfilesLive({ environmentId, input: {} }),
    useMessages(),
  );
  const canManage = useAtomValue(
    serverEnvironment.createAgentProfile.permissionAtom(environmentId),
  );
  const create = useAtomCommand(serverEnvironment.createAgentProfile, {
    label: "workspace agent profile create",
  });
  const update = useAtomCommand(serverEnvironment.updateAgentProfile, {
    label: "workspace agent profile update",
  });
  const [busy, setBusy] = useState(false);

  if (!canManage || profilesQuery.data === null) return null;
  const linked = linkedAgentProfile(agent, profilesQuery.data.profiles);

  const save = async () => {
    if (busy) return;
    setBusy(true);
    const fields = linked
      ? linkedProfileUpdateFields(agent, linked)
      : workspaceAgentProfileFields(agent);
    const result = linked
      ? await update({
          environmentId,
          input: { ...fields, id: linked.id, expectedRevision: linked.revision },
        })
      : await create({ environmentId, input: fields });
    setBusy(false);
    if (result._tag === "Failure") {
      if (isAtomCommandInterrupted(result)) return;
      toastManager.add({
        type: "error",
        title: gt("Could not save the agent profile"),
        description: String(squashAtomCommandFailure(result)),
      });
      return;
    }
    onLinked(result.value.profile.id);
    toastManager.add({
      type: "success",
      title: linked
        ? gt("Agent profile updated")
        : gt("Saved as agent profile {name}", { name: result.value.profile.name }),
      description: gt("Start a thread with it from the composer's profile picker."),
    });
  };

  return (
    <Button size="xs" variant="outline" disabled={busy} onClick={() => void save()}>
      <UserRoundCogIcon className="size-3.5" />
      {linked ? gt("Update profile") : gt("Save as profile")}
    </Button>
  );
}
