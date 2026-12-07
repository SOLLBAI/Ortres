import { createFileRoute } from "@tanstack/react-router";

import { CreateWorkspaceFrame } from "../components/agentsWorkspace/CreateWorkspaceFrame";

interface CreateWorkspaceSearch {
  readonly type: "agent" | "team" | undefined;
  readonly template: string | undefined;
  readonly parent: string | undefined;
  /** The team whose menu opened the form, so the new agent joins it. */
  readonly groupId: string | undefined;
}

export const Route = createFileRoute("/_chat/agents/new")({
  validateSearch: (search: Record<string, unknown>): CreateWorkspaceSearch => ({
    type: search.type === "team" ? "team" : search.type === "agent" ? "agent" : undefined,
    template: typeof search.template === "string" ? search.template : undefined,
    parent: typeof search.parent === "string" ? search.parent : undefined,
    groupId: typeof search.groupId === "string" ? search.groupId : undefined,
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
      groupId={search.groupId}
    />
  );
}
