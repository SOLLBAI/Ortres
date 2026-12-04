import { T, useGT } from "gt-react";
import { BotIcon, UsersIcon } from "lucide-react";

import { Button } from "../ui/button";

/**
 * The default main-pane page for /agents: no conversation is open, whether the workspace is empty
 * or has items waiting in My Agents. Creating an agent is the primary action; teams are secondary.
 */
export function AgentLanding({
  hasItems,
  onCreateAgent,
  onCreateTeam,
  onBrowse,
}: {
  hasItems: boolean;
  onCreateAgent: () => void;
  onCreateTeam: () => void;
  onBrowse: () => void;
}) {
  const gt = useGT();
  return (
    <div className="grid min-h-0 flex-1 place-items-center p-8 text-center">
      <div className="max-w-sm">
        <BotIcon className="mx-auto size-8 text-muted-foreground" />
        <h2 className="mt-3 text-lg font-semibold">
          <T>Create your agent</T>
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          {hasItems ? (
            <T>No conversation is selected. Create a new agent, or pick one from My Agents.</T>
          ) : (
            <T>Start with one agent. You can add teammates or a whole team later.</T>
          )}
        </p>
        <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
          <Button size="sm" onClick={onCreateAgent}>
            <BotIcon className="size-3.5" />
            {gt("Create your agent")}
          </Button>
          <Button size="sm" variant="outline" onClick={onCreateTeam}>
            <UsersIcon className="size-3.5" />
            {gt("Create a team")}
          </Button>
          <Button size="sm" variant="ghost" onClick={onBrowse}>
            {gt("Browse templates")}
          </Button>
        </div>
      </div>
    </div>
  );
}
