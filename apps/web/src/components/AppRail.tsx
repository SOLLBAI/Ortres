import { useLocation, useNavigate } from "@tanstack/react-router";
import {
  BotIcon,
  ChartNoAxesColumnIcon,
  MessageSquareIcon,
  SettingsIcon,
  StoreIcon,
  type LucideIcon,
} from "lucide-react";
import { useGT } from "gt-react";
import type { ReactNode } from "react";

import { useIssuesSupported, usePullRequestsSupported } from "../state/environments";
import { readIssueListPreferences } from "./issue/issueListPreferences";
import { IssueGlyph } from "./issue/issuePresentation";
import { readPullRequestListPreferences } from "./pullRequest/pullRequestListPreferences";
import { PullRequestGlyph } from "./pullRequest/pullRequestIcons";
import { Button } from "./ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

function RailButton({
  active,
  children,
  label,
  onClick,
}: {
  active: boolean;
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
            className="size-10"
            onClick={onClick}
            size="icon"
            variant={active ? "secondary" : "ghost"}
          />
        }
      >
        {children}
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

  const threadsActive =
    pathname === "/" ||
    pathname === "/new" ||
    pathname === "/threads" ||
    pathname.startsWith("/threads/") ||
    pathname.startsWith("/draft/") ||
    pathname.startsWith("/linked/") ||
    pathname.startsWith("/projects/");

  const items: RailItem[] = [
    {
      id: "threads",
      label: gt("Threads"),
      icon: MessageSquareIcon,
      active: threadsActive,
      onClick: () => void navigate({ to: "/" }),
    },
    {
      id: "agents",
      label: gt("Agents"),
      icon: BotIcon,
      active: pathname === "/settings/providers",
      onClick: () => void navigate({ to: "/settings/providers" }),
    },
    {
      id: "marketplace",
      label: gt("Marketplace"),
      icon: StoreIcon,
      active: pathname === "/settings/skills",
      onClick: () => void navigate({ to: "/settings/skills" }),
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
            label: gt("Issues"),
            icon: IssueGlyph.issue,
            active: pathname === "/issues",
            onClick: () => void navigate({ to: "/issues", search: readIssueListPreferences() }),
          } satisfies RailItem,
        ]
      : []),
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
    >
      {items.map(({ active, icon: Icon, id, label, onClick }) => (
        <RailButton active={active} key={id} label={label} onClick={onClick}>
          <Icon className="size-5" />
        </RailButton>
      ))}
      <div className="mt-auto">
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
