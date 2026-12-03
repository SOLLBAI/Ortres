import { createFileRoute, Navigate } from "@tanstack/react-router";

import { useAgentsWorkspaceContext } from "../components/agentsWorkspace/AgentsWorkspaceContext";
import { CreateWorkspaceFrame } from "../components/agentsWorkspace/CreateWorkspaceFrame";

export const Route = createFileRoute("/_chat/agents/$agentId/edit")({
  component: EditAgentRoute,
});

function EditAgentRoute() {
  const { agentId } = Route.useParams();
  const { workspace } = useAgentsWorkspaceContext();
  const exists = workspace.state.agents.some((agent) => agent.id === agentId);

  if (!exists) return <Navigate to="/agents" search={{}} replace />;
  return (
    <CreateWorkspaceFrame
      agentId={agentId}
      initialType="agent"
      templateId={undefined}
      parentId={undefined}
    />
  );
}
