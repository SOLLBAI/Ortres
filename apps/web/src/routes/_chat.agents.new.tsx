import { createFileRoute } from "@tanstack/react-router";

import { CreateWorkspaceFrame } from "../components/agentsWorkspace/CreateWorkspaceFrame";

interface CreateWorkspaceSearch {
  readonly type: "agent" | "team" | undefined;
  readonly template: string | undefined;
  readonly parent: string | undefined;
}

export const Route = createFileRoute("/_chat/agents/new")({
  validateSearch: (search: Record<string, unknown>): CreateWorkspaceSearch => ({
    type: search.type === "team" ? "team" : search.type === "agent" ? "agent" : undefined,
    template: typeof search.template === "string" ? search.template : undefined,
    parent: typeof search.parent === "string" ? search.parent : undefined,
  }),
  component: CreateWorkspaceRoute,
});

function CreateWorkspaceRoute() {
  const search = Route.useSearch();
  return (
    <CreateWorkspaceFrame
      initialType={search.type}
      templateId={search.template}
      parentId={search.parent}
    />
  );
}
