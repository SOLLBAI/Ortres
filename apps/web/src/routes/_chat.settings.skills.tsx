import { createFileRoute } from "@tanstack/react-router";
import { AgentAssetsSettingsPanel } from "../components/settings/AgentAssetsSettings";

export const Route = createFileRoute("/_chat/settings/skills")({
  component: AgentAssetsSettingsPanel,
});
