import { useLocation, useNavigate } from "@tanstack/react-router";
import {
  BotIcon,
  ChartNoAxesColumnIcon,
  ListTodoIcon,
  MessageSquareIcon,
  PuzzleIcon,
  SettingsIcon,
  StoreIcon,
  type LucideIcon,
} from "lucide-react";
import { useGT } from "gt-react";
import type { ReactNode } from "react";

import { isChatPathname } from "../customSchemePages";
import { useIssuesSupported, usePullRequestsSupported } from "../state/environments";
import { useVisibleThreadShells } from "../state/entities";
import { useUiStateStore } from "../uiStateStore";
import { AppRailAccountButton } from "./AppRailAccountButton";
import { resolveLastVisitedChatThread } from "./chatSidebarThread";
import { readIssueListPreferences } from "./issue/issueListPreferences";
import { IssueGlyph } from "./issue/issuePresentation";
import { readPullRequestListPreferences } from "./pullRequest/pullRequestListPreferences";
import { PullRequestGlyph } from "./pullRequest/pullRequestIcons";
import { openM3PluginsManager, useM3PluginsState } from "./m3PluginsStore";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

function RailButton({
  active,
  badge,
  children,
  label,
  onClick,
}: {
  active: boolean;
  badge?: number;
  children: ReactNode;
  label: string;
  onClick: () => void;
}) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            aria-current={active ? "page" : undefined}
            aria-label={label}
            className="relative size-10"
            onClick={onClick}
            size="icon"
            variant={active ? "secondary" : "ghost"}
          />
        }
      >
        {children}
        {badge !== undefined && badge > 0 ? (
          <Badge
            className="pointer-events-none absolute -top-1 -right-1"
            size="sm"
            variant="secondary"
          >
            {badge}
          </Badge>
        ) : null}
      </TooltipTrigger>
      <TooltipPopup side="right">{label}</TooltipPopup>
    </Tooltip>
  );
}

interface RailItem {
  active: boolean;
  icon: LucideIcon;
  id: string;
  label: string;
  onClick: () => void;
}

export function AppRail() {
  const gt = useGT();
  const navigate = useNavigate();
  const pathname = useLocation({ select: (location) => location.pathname });
  const pullRequestsSupported = usePullRequestsSupported();
  const issuesSupported = useIssuesSupported();
  const threads = useVisibleThreadShells();
  const lastVisitedAtById = useUiStateStore((state) => state.threadLastVisitedAtById);
  const { activeCount: pluginCount } = useM3PluginsState();

  const threadsActive = isChatPathname(pathname);

  const openLastThread = () => {
    const last = resolveLastVisitedChatThread(threads, lastVisitedAtById);
    if (last) {
      void navigate({
        to: "/$environmentId/$threadId",
        params: {
          environmentId: last.environmentId,
          threadId: last.id,
        },
      });
      return;
    }
    void navigate({ to: "/" });
  };

  const items: RailItem[] = [
    {
      id: "threads",
      label: gt("Threads"),
      icon: MessageSquareIcon,
      active: threadsActive,
      onClick: openLastThread,
    },
    {
      id: "agents",
      label: gt("Agents"),
      icon: BotIcon,
      active: pathname === "/agents",
      onClick: () => void navigate({ to: "/agents", search: {} }),
    },
    {
      id: "marketplace",
      label: gt("Marketplace"),
      icon: StoreIcon,
      active: pathname === "/marketplace",
      onClick: () => void navigate({ to: "/marketplace" }),
    },
    ...(pullRequestsSupported
      ? [
          {
            id: "pull-requests",
            label: gt("Pull requests"),
            icon: PullRequestGlyph.pullRequest,
            active: pathname === "/pull-requests",
            onClick: () =>
              void navigate({
                to: "/pull-requests",
                search: readPullRequestListPreferences(),
              }),
          } satisfies RailItem,
        ]
      : []),
    ...(issuesSupported
      ? [
          {
            id: "issues",
            label: gt("Issues", { $context: "sidebar link to the list of issues" }),
            icon: IssueGlyph.issue,
            active: pathname === "/issues",
            onClick: () => void navigate({ to: "/issues", search: readIssueListPreferences() }),
          } satisfies RailItem,
        ]
      : []),
    {
      id: "todo",
      label: gt("To-do list"),
      icon: ListTodoIcon,
      active: pathname === "/tasks",
      onClick: () => void navigate({ to: "/tasks" }),
    },
    {
      id: "usage",
      label: gt("Usage"),
      icon: ChartNoAxesColumnIcon,
      active: pathname === "/usage",
      onClick: () => void navigate({ to: "/usage" }),
    },
  ];

  const settingsItem: RailItem = {
    id: "settings",
    label: gt("Settings"),
    icon: SettingsIcon,
    active: pathname === "/settings" || pathname.startsWith("/settings/"),
    onClick: () => void navigate({ to: "/settings" }),
  };

  return (
    <nav
      aria-label={gt("Primary navigation")}
      className="surface-grain relative z-20 hidden h-full w-(--app-rail-width) shrink-0 flex-col items-center gap-1.5 border-r border-sidebar-border bg-sidebar pt-2 pb-2 text-sidebar-foreground md:flex"
      data-app-rail=""
      // The rail is how the user moves between pages, so it stays clickable while a custom
      // scheme edit owns the page instead of blocking every navigation.

      data-custom-edit-nav=""
    >
      {items.map(({ active, icon: Icon, id, label, onClick }) => (
        <RailButton active={active} key={id} label={label} onClick={onClick}>
          <Icon className="size-5" />
        </RailButton>
      ))}
      <div className="mt-auto flex flex-col gap-1.5">
        <RailButton
          active={false}
          badge={pluginCount}
          label={gt("Plugins")}
          onClick={openM3PluginsManager}
        >
          <PuzzleIcon className="size-5" />
        </RailButton>
        <AppRailAccountButton />
        <RailButton
          active={settingsItem.active}
          label={settingsItem.label}
          onClick={settingsItem.onClick}
        >
          <SettingsIcon className="size-5" />
        </RailButton>
      </div>
    </nav>
  );
}
