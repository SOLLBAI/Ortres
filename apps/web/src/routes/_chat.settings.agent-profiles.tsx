import { createFileRoute } from "@tanstack/react-router";

import { AgentProfilesSettings } from "../components/settings/AgentProfilesSettings";

export const Route = createFileRoute("/_chat/settings/agent-profiles")({
  component: AgentProfilesSettings,
});
