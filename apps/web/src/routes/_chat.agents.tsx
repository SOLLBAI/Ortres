import { createFileRoute } from "@tanstack/react-router";

import { AgentsWorkspacePage } from "../components/agentsWorkspace/AgentsWorkspacePage";

interface AgentsSearch {
  readonly agent?: string | undefined;
  readonly team?: string | undefined;
}

export const Route = createFileRoute("/_chat/agents")({
  validateSearch: (search: Record<string, unknown>): AgentsSearch => ({
    agent: typeof search.agent === "string" ? search.agent : undefined,
    team: typeof search.team === "string" ? search.team : undefined,
  }),
  component: AgentsWorkspaceRoute,
});

function AgentsWorkspaceRoute() {
  const search = Route.useSearch();
  return (
    <AgentsWorkspacePage
      requestedConversation={
        search.agent !== undefined
          ? { kind: "agent" as const, id: search.agent }
          : search.team !== undefined
            ? { kind: "group" as const, id: search.team }
            : null
      }
    />
  );
}
