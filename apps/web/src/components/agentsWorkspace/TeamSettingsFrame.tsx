import { Navigate } from "@tanstack/react-router";
import { msg, T, useGT, useMessages } from "gt-react";
import {
  GitBranchIcon,
  RotateCcwIcon,
  ShieldIcon,
  SlidersHorizontalIcon,
  TimerIcon,
} from "lucide-react";
import { useRef, useState, type ComponentType } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { cn } from "~/lib/utils";
import { AppRouteModal } from "../AppRouteModal";
import { useCloseAppModal } from "../sidebar/mainAppLocation";
import { Button } from "../ui/button";
import { useAgentsWorkspaceContext } from "./AgentsWorkspaceContext";
import { ManagerSettingsPanel, type ManagerSettingsSection } from "./ManagerSettingsPanel";
import { managerSettings, MANAGER_DEFAULTS, type ManagerSettings } from "./managerPackage";
import { AgentAvatar } from "./WorkspaceChrome";
import { teamMembers } from "./workspaceChat";

const SECTIONS: ReadonlyArray<{
  readonly id: ManagerSettingsSection;
  readonly label: string;
  readonly icon: ComponentType<{ className?: string }>;
}> = [
  { id: "decisions", label: msg("Decisions"), icon: SlidersHorizontalIcon },
  { id: "access", label: msg("Access"), icon: ShieldIcon },
  { id: "pace", label: msg("Pace"), icon: TimerIcon },
  { id: "stopped", label: msg("When a member stops"), icon: RotateCcwIcon },
  { id: "code", label: msg("Code"), icon: GitBranchIcon },
];

/** The settings changed from `initial`, so Save does not revert what changed elsewhere. */
function changedSettings(draft: ManagerSettings, initial: ManagerSettings) {
  return Object.fromEntries(
    Object.entries(draft).filter(
      ([key, value]) =>
        JSON.stringify(value) !== JSON.stringify(initial[key as keyof ManagerSettings]),
    ),
  ) as Partial<ManagerSettings>;
}

/**
 * A team's settings in the create-style window: a rail of the setting groups, the selected group
 * in the middle, and Close / Save in the footer. Changes are staged until Save.
 */
export function TeamSettingsFrame({ groupId }: { groupId: string }) {
  const gt = useGT();
  const messages = useMessages();
  const { project, workspace, providerOptions } = useAgentsWorkspaceContext();
  const group = workspace.state.groups.find((candidate) => candidate.id === groupId) ?? null;
  const [initial] = useState<ManagerSettings | null>(() =>
    group === null ? null : managerSettings(group),
  );
  const [draft, setDraft] = useState<ManagerSettings>(() => initial ?? MANAGER_DEFAULTS);
  // Apply-to-all is staged like the settings, at the access chosen when it was pressed.
  const [accessForFollowing, setAccessForFollowing] =
    useState<ManagerSettings["defaultExecutionMode"]>(null);
  const [section, setSection] = useState<ManagerSettingsSection>("decisions");
  const leaving = useRef(false);
  const closeAppModal = useCloseAppModal("/agents");

  if (group === null) return <Navigate to="/agents" search={{}} replace />;

  const members = teamMembers(group.id, workspace.state.agents);
  const followingMembers = members.filter((member) => member.followsTeamAccess === true).length;
  const changed = initial === null ? {} : changedSettings(draft, initial);
  const dirty = Object.keys(changed).length > 0 || accessForFollowing !== null;
  const canSave = dirty && workspace.canOperate;

  const close = () => {
    leaving.current = true;
    closeAppModal();
  };

  const requestClose = () => {
    if (leaving.current || !dirty) return true;
    const confirmation = requestConfirmDialog(gt("Discard your changes?"), {
      variant: "destructive",
      initialFocus: "cancel",
    });
    if (confirmation === undefined) return true;
    void confirmation.then((confirmed) => {
      if (confirmed) close();
    });
    return false;
  };

  const closeClicked = () => {
    if (!dirty) close();
    else requestClose();
  };

  const save = () => {
    if (!canSave) return;
    const { defaultExecutionMode, ...patch } = changed;
    const groupPatch = {
      ...patch,
      ...(defaultExecutionMode == null ? {} : { defaultExecutionMode }),
    };
    if (Object.keys(groupPatch).length > 0) workspace.updateGroup(group.id, groupPatch);
    if (accessForFollowing !== null) {
      for (const member of members) {
        if (member.followsTeamAccess === true) {
          workspace.updateAgent(member.id, {
            executionMode: accessForFollowing,
            followsTeamAccess: false,
          });
        }
      }
    }
    close();
  };

  const applyAccessToAll = () => {
    if (draft.defaultExecutionMode != null) setAccessForFollowing(draft.defaultExecutionMode);
  };

  return (
    <AppRouteModal
      label={gt("Team settings")}
      onClose={close}
      onRequestClose={requestClose}
      className="sm:border-foreground/25 sm:ring-1 sm:ring-foreground/10"
    >
      <div className="relative flex min-h-0 flex-1">
        <nav className="hidden w-56 shrink-0 flex-col border-e border-foreground/15 bg-muted/30 p-3 sm:flex">
          <div className="mb-4 flex items-start gap-2.5 border-b border-border/60 px-1 pb-4">
            <AgentAvatar
              name={group.name}
              color={group.color}
              avatar={group.avatar}
              size="lg"
              square
            />
            <div className="min-w-0">
              <p className="text-3xs uppercase tracking-widest text-muted-foreground">
                {gt("Settings")}
              </p>
              <p className="mt-0.5 truncate text-sm font-semibold">{group.name}</p>
              <p className="mt-0.5 line-clamp-2 text-3xs leading-relaxed text-muted-foreground">
                {group.description || gt("A coordinated team of agents.")}
              </p>
            </div>
          </div>
          <ul className="space-y-0.5">
            {SECTIONS.map((entry) => {
              const Icon = entry.icon;
              const active = entry.id === section;
              return (
                <li key={entry.id}>
                  <button
                    type="button"
                    aria-current={active ? "page" : undefined}
                    className={cn(
                      "flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors",
                      active
                        ? "bg-accent text-foreground"
                        : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
                    )}
                    onClick={() => setSection(entry.id)}
                  >
                    <Icon className="size-3.5 shrink-0" />
                    <span className="truncate">{messages(entry.label)}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </nav>

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border px-4">
            <p className="min-w-0 flex-1 truncate text-sm font-semibold">
              <T>Team settings</T>
            </p>
          </header>
          <nav className="flex shrink-0 gap-1 overflow-x-auto border-b border-border px-2 py-1.5 sm:hidden">
            {SECTIONS.map((entry) => {
              const active = entry.id === section;
              return (
                <button
                  key={entry.id}
                  type="button"
                  aria-current={active ? "page" : undefined}
                  className={cn(
                    "shrink-0 rounded-md px-2.5 py-1 text-xs transition-colors",
                    active
                      ? "bg-accent text-foreground"
                      : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
                  )}
                  onClick={() => setSection(entry.id)}
                >
                  {messages(entry.label)}
                </button>
              );
            })}
          </nav>

          <div className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-4 sm:p-6">
            <div className="mx-auto max-w-2xl">
              <ManagerSettingsPanel
                section={section}
                value={draft}
                onChange={(patch) => setDraft((current) => ({ ...current, ...patch }))}
                disabled={!workspace.canOperate}
                providers={providerOptions}
                environmentId={project.environmentId}
                followingMembers={followingMembers}
                onApplyAccessToAll={applyAccessToAll}
              />
            </div>
          </div>

          <footer className="flex h-14 shrink-0 items-center gap-2 border-t border-border px-4">
            <span className="min-w-0 flex-1 truncate text-3xs text-muted-foreground">
              {dirty ? <T>Unsaved changes</T> : null}
            </span>
            <Button size="sm" variant="ghost-muted" onClick={closeClicked}>
              <T>Close</T>
            </Button>
            <Button size="sm" disabled={!canSave} onClick={save}>
              {gt("Save")}
            </Button>
          </footer>
        </div>
      </div>
    </AppRouteModal>
  );
}
