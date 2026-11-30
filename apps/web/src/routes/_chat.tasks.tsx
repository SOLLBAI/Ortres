import { createFileRoute } from "@tanstack/react-router";

import { ProjectTasksPage } from "../components/tasks/ProjectTasksPage";

export const Route = createFileRoute("/_chat/tasks")({
  component: ProjectTasksPage,
});
