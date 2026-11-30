import { useLocation, useNavigate } from "@tanstack/react-router";

import { msg } from "gt-react";

/**
 * The board and the calendar are two views of one task list, so they share one
 * entry point. Switching is a route change, which keeps browser history intact.
 */
export function TaskViewTabs() {
  const navigate = useNavigate();
  const pathname = useLocation({ select: (location) => location.pathname });
  const calendarActive = pathname === "/calendar";

  return (
    <div className="flex items-center gap-0.5 rounded-md border border-white/10 p-0.5">
      {[
        { label: msg("Board"), to: "/tasks", active: !calendarActive },
        { label: msg("Calendar"), to: "/calendar", active: calendarActive },
      ].map((tab) => (
        <button
          key={tab.to}
          type="button"
          onClick={() => void navigate({ to: tab.to })}
          className={`rounded px-2 py-0.5 text-xs transition-colors ${
            tab.active
              ? "bg-white/10 text-foreground"
              : "text-muted-foreground hover:text-foreground"
          }`}
        >
          {tab.label}
        </button>
      ))}
    </div>
  );
}
