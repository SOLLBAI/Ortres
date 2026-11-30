import { createFileRoute } from "@tanstack/react-router";

import { AgentsWorkspacePage } from "../components/agentsWorkspace/AgentsWorkspacePage";

export const Route = createFileRoute("/_chat/agents")({
  component: AgentsWorkspacePage,
});
