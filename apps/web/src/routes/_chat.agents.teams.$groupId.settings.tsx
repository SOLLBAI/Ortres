import { createFileRoute } from "@tanstack/react-router";

import { TeamSettingsFrame } from "../components/agentsWorkspace/TeamSettingsFrame";

export const Route = createFileRoute("/_chat/agents/teams/$groupId/settings")({
  component: TeamSettingsRoute,
});

function TeamSettingsRoute() {
  const { groupId } = Route.useParams();
  return <TeamSettingsFrame groupId={groupId} />;
}
