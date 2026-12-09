import {
  ArrowLeftIcon,
  ArrowRightIcon,
  BotIcon,
  ChartNoAxesColumnIcon,
  FolderPlusIcon,
  ListTodoIcon,
  MessageSquareIcon,
  SettingsIcon,
  SquarePenIcon,
  StoreIcon,
  type LucideIcon,
} from "lucide-react";
import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import { T, useGT } from "gt-react";
import { memo } from "react";
import { Link, useLocation, useNavigate, useRouter } from "@tanstack/react-router";

import { useAtomValue } from "@effect/atom-react";
import { shortcutLabelForCommand } from "../../keybindings";
import type { HistoryDirection } from "../../navigationHistory";
import { primaryServerKeybindingsAtom } from "../../state/server";
import { useEnvironmentIdentificationMode } from "../../hooks/useSettings";
import { useEnvironmentStageLabel } from "../SidebarStageBackdrop";
import { resolveEnvironmentStagePill } from "../../branding.logic";

import { cn } from "../../lib/utils";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { useIssuesSupported, usePullRequestsSupported } from "../../state/environments";
import {
  SidebarFooter,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarTrigger,
  useSidebar,
} from "../ui/sidebar";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { readPullRequestListPreferences } from "../pullRequest/pullRequestListPreferences";
import { readIssueListPreferences } from "../issue/issueListPreferences";
import { IssueGlyph } from "../issue/issuePresentation";
import { isSidebarUtilityPage, useNavigateToMainApp } from "./mainAppLocation";
import { SidebarThreadUndoNotice } from "./SidebarThreadUndoNotice";
import { SidebarProviderUpdatePill } from "./SidebarProviderUpdatePill";
import { SidebarUpdateArchitectureWarning, SidebarUpdatePill } from "./SidebarUpdatePill";
import { PullRequestGlyph } from "~/components/pullRequest/pullRequestIcons";
import { observeResize } from "~/lib/observeResize";
import { OrtresMark } from "../OrtresMark";
import { OrtresWordmark } from "../OrtresWordmark";

export const SidebarChromeHeader = memo(function SidebarChromeHeader({
  isElectron,
  newThreadDisabled,
  onNewProject,
  onNewThread,
}: {
  isElectron: boolean;
  newThreadDisabled: boolean;
  onNewProject: () => void;
  onNewThread: (event: ReactMouseEvent) => void;
}) {
  const gt = useGT();
  const environmentIdentificationMode = useEnvironmentIdentificationMode();
  const environmentStagePill = resolveEnvironmentStagePill({
    mode: environmentIdentificationMode,
    stageLabel: useEnvironmentStageLabel(),
  });

  return (
    <div
      className={cn("relative flex shrink-0 flex-col gap-1 pr-3 pb-1", isElectron && "drag-region")}
      data-sidebar-chrome-header=""
    >
      <div className="flex h-[var(--workspace-topbar-height)] shrink-0 flex-row items-center gap-2">
        <div className="relative top-[calc(var(--workspace-controls-top)-env(safe-area-inset-top))] z-10 ml-[calc(var(--workspace-controls-left)+1px-env(safe-area-inset-left))] flex shrink-0 items-center md:hidden">
          <SidebarTrigger
            className="relative top-auto translate-y-0"
            aria-label={gt("Toggle main sidebar")}
          />
        </div>
        <div className="relative z-10 flex h-8 min-w-0 flex-1 items-center gap-x-2 overflow-hidden py-0.5">
          <SidebarBrand onBackdrop={false} />
          {environmentStagePill === null ? null : (
            <Badge className="shrink-0" size="sm" variant="outline">
              {environmentStagePill}
            </Badge>
          )}
        </div>
        {isElectron ? (
          <div className="relative z-10 hidden shrink-0 items-center gap-0.5 md:flex">
            <HistoryNavigationButton direction="back" />
            <HistoryNavigationButton direction="forward" />
          </div>
        ) : null}
      </div>
      <div className="relative z-10 flex w-full flex-col gap-1 px-2">
        <Button
          className="w-full"
          disabled={newThreadDisabled}
          size="compact"
          variant="secondary"
          onClick={onNewThread}
        >
          <SquarePenIcon className="size-3.5" />
          <T>New thread</T>
        </Button>
        <Button className="w-full" size="compact" variant="ghost" onClick={onNewProject}>
          <FolderPlusIcon className="size-3.5" />
          <T>New project</T>
        </Button>
      </div>
    </div>
  );
});

export function SidebarBrandWidthProbe({
  isElectron,
  onWidthChange,
}: {
  isElectron: boolean;
  onWidthChange: (width: number) => void;
}) {
  const observeWidth = (probe: HTMLDivElement) => {
    return observeResize(probe, ([entry]) => {
      if (entry) onWidthChange(entry.borderBoxSize[0]?.inlineSize ?? probe.offsetWidth);
    });
  };

  return (
    <div
      aria-hidden="true"
      className="pointer-events-none invisible fixed top-0 left-0 flex w-max border-r border-transparent pr-3"
      ref={observeWidth}
    >
      <div className="ml-[var(--workspace-titlebar-content-left)] flex gap-1">
        <SidebarBrandMark onBackdrop={false} />
        {isElectron ? <div className="w-[calc(2*var(--workspace-titlebar-control-size))]" /> : null}
      </div>
    </div>
  );
}

function HistoryNavigationButton({ direction }: { direction: HistoryDirection }) {
  const router = useRouter();
  const keybindings = useAtomValue(primaryServerKeybindingsAtom);
  const gt = useGT();
  const label = direction === "back" ? gt("Go back") : gt("Go forward");
  const shortcutLabel = shortcutLabelForCommand(
    keybindings,
    direction === "back" ? "navigation.back" : "navigation.forward",
  );
  const Icon = direction === "back" ? ArrowLeftIcon : ArrowRightIcon;
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            aria-label={label}
            className="pointer-events-auto [-webkit-app-region:no-drag]"
            onClick={() => {
              if (direction === "back") router.history.back();
              else router.history.forward();
            }}
            size="icon-sm"
            variant="ghost"
          />
        }
      >
        <Icon className="size-3.5" />
      </TooltipTrigger>
      <TooltipPopup side="bottom">
        {label}
        {shortcutLabel ? ` (${shortcutLabel})` : ""}
      </TooltipPopup>
    </Tooltip>
  );
}
function SidebarBrand({ onBackdrop }: { onBackdrop: boolean }) {
  const gt = useGT();
  return (
    <Link
      aria-label={gt("Ortres home")}
      className={cn(
        "relative z-10 ml-[var(--workspace-titlebar-content-left)] hidden h-8 w-fit min-w-0 shrink-0 items-center overflow-hidden rounded-md outline-hidden ring-ring focus-visible:ring-2 focus-visible:ring-inset md:flex",
        onBackdrop ? "text-white" : "text-foreground",
      )}
      to="/"
    >
      <SidebarBrandMark onBackdrop={onBackdrop} />
    </Link>
  );
}

function SidebarBrandMark({ onBackdrop }: { onBackdrop: boolean }) {
  return (
    <span className="inline-flex min-w-0 items-center gap-2">
      <OrtresMark className="size-6 shrink-0" aria-hidden />
      <OrtresWordmark
        className="h-5 w-auto shrink-0"
        tone={onBackdrop ? "chrome" : "auto"}
        glow={false}
        aria-hidden
      />
      {/* oxlint-disable-next-line t3code/no-untranslated-copy -- product name */}
      <span className="sr-only">{"Ortres"}</span>
    </span>
  );
}

function SidebarUtilityItem({
  icon,
  label,
  onClick,
}: {
  icon: ReactNode;
  label: string;
  onClick: () => void;
}) {
  return (
    <SidebarMenuItem className="shrink-0 md:hidden">
      <Tooltip>
        <TooltipTrigger
          render={
            <SidebarMenuButton aria-label={label} onClick={onClick} size="icon">
              {icon}
            </SidebarMenuButton>
          }
        />
        <TooltipPopup side="top">{label}</TooltipPopup>
      </Tooltip>
    </SidebarMenuItem>
  );
}

const SidebarUtilityMenu = memo(function SidebarUtilityMenu() {
  const navigate = useNavigate();
  const navigateToMainApp = useNavigateToMainApp();
  const gt = useGT();
  const { isMobile, setOpenMobile } = useSidebar();
  const isOnUtilityPage = useLocation({
    select: (location) => isSidebarUtilityPage(location.pathname),
  });
  const pullRequestsSupported = usePullRequestsSupported();
  const issuesSupported = useIssuesSupported();
  const closeMobileSidebar = () => {
    if (isMobile) {
      setOpenMobile(false);
    }
  };
  const handlePullRequestsClick = () => {
    closeMobileSidebar();
    void navigate({
      to: "/pull-requests",
      search: readPullRequestListPreferences(),
    });
  };
  const handleIssuesClick = () => {
    closeMobileSidebar();
    void navigate({ to: "/issues", search: readIssueListPreferences() });
  };
  const handleSettingsClick = () => {
    closeMobileSidebar();
    void navigate({ to: "/settings" });
  };

  const handleUsageClick = () => {
    if (isMobile) {
      setOpenMobile(false);
    }
    void navigate({ to: "/usage" });
  };

  const handleBackClick = () => {
    closeMobileSidebar();
    void navigateToMainApp();
  };

  return (
    <SidebarMenu className="flex-row items-center">
      {isOnUtilityPage ? (
        <SidebarMenuItem className="min-w-0 flex-1 md:hidden">
          <SidebarMenuButton onClick={handleBackClick}>
            <ArrowLeftIcon />
            <span>
              <T>Back</T>
            </span>
          </SidebarMenuButton>
        </SidebarMenuItem>
      ) : (
        <>
          <SidebarUtilityItem
            icon={<SettingsIcon />}
            label={gt("Settings")}
            onClick={handleSettingsClick}
          />
          {pullRequestsSupported ? (
            <SidebarUtilityItem
              icon={<PullRequestGlyph.pullRequest />}
              label={gt("Pull requests")}
              onClick={handlePullRequestsClick}
            />
          ) : null}
          {issuesSupported ? (
            <SidebarUtilityItem
              icon={<IssueGlyph.issue />}
              label={gt("Issues", { $context: "sidebar link to the list of issues" })}
              onClick={handleIssuesClick}
            />
          ) : null}
          <SidebarUtilityItem
            icon={<ChartNoAxesColumnIcon />}
            label={gt("Usage")}
            onClick={handleUsageClick}
          />
        </>
      )}
      <SidebarThreadUndoNotice />
      <SidebarUpdatePill />
    </SidebarMenu>
  );
});

/**
 * Full navigation menu for the mobile sheet on full-width pages (agents, marketplace,
 * pull-requests, tasks) where the thread sidebar is hidden. Mirrors the desktop rail so
 * narrow-screen users can reach every top-level page, not just the utility links.
 */
export function MobileNavigationMenu() {
  const navigate = useNavigate();
  const gt = useGT();
  const { isMobile, setOpenMobile } = useSidebar();
  const pathname = useLocation({ select: (location) => location.pathname });
  const pullRequestsSupported = usePullRequestsSupported();
  const issuesSupported = useIssuesSupported();

  const closeMobileSidebar = () => {
    if (isMobile) {
      setOpenMobile(false);
    }
  };

  const navigateTo = (href: string) => {
    closeMobileSidebar();
    void navigate({ to: href });
  };

  const threadsActive =
    pathname === "/" ||
    pathname === "/new" ||
    pathname === "/threads" ||
    pathname.startsWith("/threads/") ||
    pathname.startsWith("/draft/") ||
    pathname.startsWith("/linked/") ||
    pathname.startsWith("/projects/");

  type NavItem = {
    readonly id: string;
    readonly label: string;
    readonly icon: LucideIcon;
    readonly active: boolean;
    readonly onClick: () => void;
  };

  const items: NavItem[] = [
    {
      id: "threads",
      label: gt("Threads"),
      icon: MessageSquareIcon,
      active: threadsActive,
      onClick: () => navigateTo("/"),
    },
    {
      id: "agents",
      label: gt("Agents"),
      icon: BotIcon,
      active: pathname === "/agents",
      onClick: () => navigateTo("/agents"),
    },
    {
      id: "marketplace",
      label: gt("Marketplace"),
      icon: StoreIcon,
      active: pathname === "/marketplace",
      onClick: () => navigateTo("/marketplace"),
    },
    ...(pullRequestsSupported
      ? [
          {
            id: "pull-requests",
            label: gt("Pull requests"),
            icon: PullRequestGlyph.pullRequest as LucideIcon,
            active: pathname === "/pull-requests",
            onClick: () => {
              closeMobileSidebar();
              void navigate({ to: "/pull-requests", search: readPullRequestListPreferences() });
            },
          } satisfies NavItem,
        ]
      : []),
    ...(issuesSupported
      ? [
          {
            id: "issues",
            label: gt("Issues", { $context: "sidebar link to the list of issues" }),
            icon: IssueGlyph.issue as LucideIcon,
            active: pathname === "/issues",
            onClick: () => {
              closeMobileSidebar();
              void navigate({ to: "/issues", search: readIssueListPreferences() });
            },
          } satisfies NavItem,
        ]
      : []),
    {
      id: "todo",
      label: gt("To-do list"),
      icon: ListTodoIcon,
      active: pathname === "/tasks",
      onClick: () => navigateTo("/tasks"),
    },
    {
      id: "usage",
      label: gt("Usage"),
      icon: ChartNoAxesColumnIcon,
      active: pathname === "/usage",
      onClick: () => navigateTo("/usage"),
    },
    {
      id: "settings",
      label: gt("Settings"),
      icon: SettingsIcon,
      active: pathname === "/settings" || pathname.startsWith("/settings/"),
      onClick: () => navigateTo("/settings"),
    },
  ];

  return (
    <SidebarMenu>
      {items.map(({ id, label, icon: Icon, active, onClick }) => (
        <SidebarMenuItem key={id}>
          <SidebarMenuButton isActive={active} onClick={onClick}>
            <Icon className="size-4" />
            <span>{label}</span>
          </SidebarMenuButton>
        </SidebarMenuItem>
      ))}
    </SidebarMenu>
  );
}

export const SidebarChromeFooter = memo(function SidebarChromeFooter() {
  return (
    <SidebarFooter>
      <SidebarProviderUpdatePill />
      <SidebarUpdateArchitectureWarning />
      <SidebarUtilityMenu />
    </SidebarFooter>
  );
});
