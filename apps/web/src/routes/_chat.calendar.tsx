import { createFileRoute } from "@tanstack/react-router";

import { TaskCalendarPage } from "../components/tasks/TaskCalendarPage";

export const Route = createFileRoute("/_chat/calendar")({
  component: TaskCalendarPage,
});
