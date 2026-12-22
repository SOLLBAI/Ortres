import { T, useGT } from "gt-react";
import { ArrowLeftIcon, ChevronRightIcon, PlusIcon } from "lucide-react";
import { useState } from "react";

import { Button } from "../ui/button";
import type { ProviderOption } from "./agentForm";
import { TeamMemberPicker } from "./TeamMemberPicker";
import type { TeamMemberEntry } from "./teamDraft";
import type { WorkspaceAgent } from "./types";

/** Adds existing agents to a team from its panel; new members report to the team's manager. */
export function AddTeamMembers({
  agents,
  providerOptions,
  onAdd,
  onCreateNew,
  onClose,
}: {
  /** The project's agents; only standalone ones, not in any team, are offered. */
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
  onAdd: (members: ReadonlyArray<TeamMemberEntry>) => void;
  /** Opens the window that sets up a new agent in full. */
  onCreateNew?: (() => void) | undefined;
  onClose: () => void;
}) {
  const gt = useGT();
  const [members, setMembers] = useState<ReadonlyArray<TeamMemberEntry>>([]);

  return (
    <div className="space-y-2 px-2.5 pb-3">
      <div className="flex items-center gap-1">
        <Button aria-label={gt("Back to members")} size="icon-sm" variant="ghost" onClick={onClose}>
          <ArrowLeftIcon className="size-4" />
        </Button>
        <span className="text-xs font-semibold">
          <T>Add agent</T>
        </span>
      </div>
      <TeamMemberPicker
        agents={agents}
        providerOptions={providerOptions}
        members={members}
        onChange={setMembers}
        existingOnly
      />
      {onCreateNew === undefined ? null : (
        <Button className="w-full" size="sm" variant="outline" onClick={onCreateNew}>
          <T>Create new agent</T>
          <ChevronRightIcon className="size-3.5" />
        </Button>
      )}
      <div className="flex justify-end gap-2">
        <Button size="sm" variant="ghost-muted" onClick={onClose}>
          <T>Cancel</T>
        </Button>
        <Button
          size="sm"
          disabled={members.length === 0}
          onClick={() => {
            onAdd(members);
            onClose();
          }}
        >
          <PlusIcon className="size-3.5" />
          {members.length > 1
            ? gt("Add {count} agents", { count: members.length })
            : gt("Add agent")}
        </Button>
      </div>
    </div>
  );
}
