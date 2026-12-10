import { createFileRoute, Navigate } from "@tanstack/react-router";

export const Route = createFileRoute("/_chat/agents/$agentId/edit")({
  component: EditAgentRoute,
});

/**
 * Agents are edited in Agent details now (#714); an old edit link goes back to the workspace.
 */
function EditAgentRoute() {
  return <Navigate to="/agents" search={{}} replace />;
}
