import type { EnvironmentId, MarketplaceItem, ServerProvider } from "@ortres/contracts";
import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, Trash2Icon, XIcon } from "lucide-react";
import { useState } from "react";

import { requestConfirmDialog } from "~/confirmDialog";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Dialog, DialogPopup } from "../ui/dialog";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { AgentAvatar, StatusPill } from "./WorkspaceChrome";
import { AvatarPicker } from "./AvatarPicker";
import { AGENT_TABS, AgentInspectorBody, type AgentInspectorBodyProps } from "./AgentInspector";
import { WorkspaceAgentProfileButton } from "./WorkspaceAgentProfileButton";
import { WorkspaceRailHeader, WorkspaceRailItem, WorkspaceWindow } from "./WorkspaceWindow";
import type { InspectorTab } from "./useAgentsWorkspace";
import type { AgentStatus, WorkspaceAgent } from "./types";

/** A finished status left over from an earlier run says nothing now, so only live work shows. */
const WORKING_STATUSES: ReadonlySet<AgentStatus> = new Set([
  "planning",
  "running",
  "waiting",
  "blocked",
]);

/**
 * Agent details in the create window's frame: a rail with the agent's identity and its
 * tabs, a scrolling content column at the create form's width, and a footer that closes or saves.
 * Instructions and the avatar are drafts here, so a tab can have unsaved changes.
 */
export type AgentDetailsWindowProps = {
  open: boolean;
  agent: WorkspaceAgent | null;
  tab: InspectorTab;
  environmentId?: EnvironmentId | undefined;
  projectId?: string | null;
  providerOptions: ReadonlyArray<AgentInspectorBodyProps["providerOptions"][number]>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  marketplaceError?: string | null;
  marketplaceLoading?: boolean;
  onRetryMarketplace?: (() => void) | undefined;
  tasks: ReadonlyArray<AgentInspectorBodyProps["tasks"][number]>;
  deleteDisabledReason?: string | undefined;
  onDelete: () => void;
  onTabChange: (tab: InspectorTab) => void;
  onUpdate: (patch: Partial<WorkspaceAgent>) => void;
  onClose: () => void;
  providers?: ReadonlyArray<ServerProvider> | undefined;
  group?: AgentInspectorBodyProps["group"];
  parentOptions?: AgentInspectorBodyProps["parentOptions"];
};

/**
 * A different agent, or a reopen, starts from what is already saved: the content is keyed by the
 * agent, so its drafts mount fresh instead of syncing in an effect.
 */
export function AgentDetailsWindow({ open, agent, ...props }: AgentDetailsWindowProps) {
  if (!open || agent === null) return null;
  return <AgentDetailsContent key={agent.id} agent={agent} {...props} />;
}

function AgentDetailsContent({
  agent,
  tab,
  environmentId,
  projectId,
  providerOptions,
  marketplaceItems,
  marketplaceError,
  marketplaceLoading,
  onRetryMarketplace,
  tasks,
  deleteDisabledReason,
  onDelete,
  onTabChange,
  onUpdate,
  onClose,
  providers,
  group,
  parentOptions,
}: Omit<AgentDetailsWindowProps, "open" | "agent"> & { agent: WorkspaceAgent }) {
  const gt = useGT();
  const messages = useMessages();
  // Drafts compare against what was saved when the window opened (or last saved here), so a
  // change made elsewhere meanwhile is neither shown as unsaved nor written back.
  const [saved, setSaved] = useState(() => ({
    instructions: agent.instructions,
    avatar: agent.avatar,
  }));
  const [instructions, setInstructions] = useState(agent.instructions);
  const [avatar, setAvatar] = useState<string | undefined>(agent.avatar);
  const [avatarOpen, setAvatarOpen] = useState(false);
  const [avatarBeforePick, setAvatarBeforePick] = useState<string | undefined>(agent.avatar);

  const instructionsChanged = instructions !== saved.instructions;
  const avatarChanged = avatar !== saved.avatar;
  const dirty = instructionsChanged || avatarChanged;
  const save = () => {
    if (!dirty) return;
    onUpdate({
      ...(instructionsChanged ? { instructions } : {}),
      ...(avatarChanged ? { avatar } : {}),
    });
    setSaved({ instructions, avatar });
  };
  const requestClose = () => {
    if (!dirty) {
      onClose();
      return;
    }
    const confirmation = requestConfirmDialog(
      gt("Discard your changes to {name}?", { name: agent.name }),
      { variant: "destructive", initialFocus: "cancel" },
    );
    if (confirmation === undefined) return;
    void confirmation.then((confirmed) => {
      if (confirmed) onClose();
    });
  };

  const activeTab = AGENT_TABS.some((entry) => entry.id === tab) ? tab : "settings";
  const active = AGENT_TABS.find((entry) => entry.id === activeTab) ?? AGENT_TABS[2]!;

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) requestClose();
      }}
    >
      <DialogPopup
        variant="work-window"
        showCloseButton={false}
        aria-label={gt("Agent details")}
        className="max-h-[60rem] max-w-[80rem]"
      >
        <WorkspaceWindow
          rail={
            <>
              <WorkspaceRailHeader
                icon={
                  <Popover
                    open={avatarOpen}
                    onOpenChange={(next) => {
                      setAvatarOpen(next);
                      // Cancel returns to the avatar chosen before this pick, saved or not.
                      if (next) setAvatarBeforePick(avatar);
                    }}
                  >
                    <PopoverTrigger
                      render={
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-lg"
                          aria-label={gt("Change avatar")}
                        />
                      }
                    >
                      <AgentAvatar name={agent.name} color={agent.color} avatar={avatar} />
                    </PopoverTrigger>
                    <PopoverPopup width="md" align="start" padding="compact">
                      <div className="grid gap-3">
                        <p className="text-xs font-medium text-foreground">
                          <T>Avatar</T>
                        </p>
                        <AvatarPicker
                          name={agent.name}
                          color={agent.color}
                          value={avatar}
                          onChange={setAvatar}
                        />
                        <div className="flex justify-end gap-1">
                          <Button
                            size="xs"
                            variant="ghost"
                            onClick={() => {
                              setAvatar(avatarBeforePick);
                              setAvatarOpen(false);
                            }}
                          >
                            <T>Cancel</T>
                          </Button>
                          <Button size="xs" onClick={() => setAvatarOpen(false)}>
                            <T>Done</T>
                          </Button>
                        </div>
                      </div>
                    </PopoverPopup>
                  </Popover>
                }
                title={agent.name}
                hint={[agent.role, agent.harness].filter(Boolean).join(" · ")}
              />
              <div className="mb-3 flex items-center gap-1 px-1">
                {WORKING_STATUSES.has(agent.status) ? <StatusPill status={agent.status} /> : null}
                <span className="ms-auto flex items-center gap-1">
                  {environmentId === undefined ? null : (
                    <WorkspaceAgentProfileButton
                      agent={agent}
                      environmentId={environmentId}
                      onLinked={(profileId) => onUpdate({ profileId })}
                    />
                  )}
                  <Button
                    size="icon"
                    variant="ghost-muted"
                    aria-label={gt("Delete agent")}
                    disabled={deleteDisabledReason !== undefined}
                    title={deleteDisabledReason}
                    onClick={onDelete}
                  >
                    <Trash2Icon className="size-3.5" />
                  </Button>
                </span>
              </div>
              {agent.status === "running" && agent.currentTask.trim() !== "" ? (
                // What it is doing now; finished work lives in the Tasks tab.
                <p className="mb-3 line-clamp-2 px-1 text-3xs text-muted-foreground">
                  {gt("Working on: {task}", { task: agent.currentTask })}
                </p>
              ) : null}
              <ol className="space-y-0.5">
                {AGENT_TABS.map((entry) => {
                  const isActive = entry.id === activeTab;
                  const Icon = entry.icon;
                  return (
                    <li key={entry.id}>
                      <WorkspaceRailItem
                        active={isActive}
                        onClick={() => onTabChange(entry.id as InspectorTab)}
                        leading={
                          <span
                            className={cn(
                              "grid size-5 shrink-0 place-items-center rounded-full border",
                              isActive
                                ? "border-primary bg-primary text-primary-foreground"
                                : "border-border",
                            )}
                          >
                            <Icon className="size-3" />
                          </span>
                        }
                      >
                        {messages(entry.label)}
                      </WorkspaceRailItem>
                    </li>
                  );
                })}
              </ol>
            </>
          }
        >
          <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border px-4">
            <div className="min-w-0 flex-1">
              <p className="truncate text-sm font-semibold">{messages(active.label)}</p>
              <p className="truncate text-3xs text-muted-foreground">{messages(active.hint)}</p>
            </div>
            <Button
              aria-label={gt("Close agent details")}
              size="icon-sm"
              variant="ghost"
              onClick={requestClose}
            >
              <XIcon className="size-4" />
            </Button>
          </header>

          <div className="flex shrink-0 gap-0.5 overflow-x-auto border-b border-border px-2 py-1.5 sm:hidden">
            {AGENT_TABS.map((entry) => (
              <button
                key={entry.id}
                type="button"
                aria-pressed={entry.id === activeTab}
                className={cn(
                  "flex shrink-0 items-center gap-1 rounded-md px-2 py-1 text-3xs font-medium",
                  entry.id === activeTab
                    ? "bg-accent text-foreground"
                    : "text-muted-foreground hover:bg-accent/60",
                )}
                onClick={() => onTabChange(entry.id as InspectorTab)}
              >
                <entry.icon className="size-3" />
                {messages(entry.label)}
              </button>
            ))}
          </div>

          <div
            data-slot="agent-details-scroll"
            className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-4 sm:p-6"
          >
            <AgentInspectorBody
              agent={agent}
              tab={activeTab}
              environmentId={environmentId}
              projectId={projectId}
              providerOptions={providerOptions}
              marketplaceItems={marketplaceItems}
              marketplaceError={marketplaceError}
              marketplaceLoading={marketplaceLoading}
              onRetryMarketplace={onRetryMarketplace}
              tasks={tasks}
              onUpdate={onUpdate}
              providers={providers}
              group={group}
              parentOptions={parentOptions}
              instructions={instructions}
              onInstructionsChange={setInstructions}
            />
          </div>

          <footer className="flex h-14 shrink-0 items-center gap-2 border-t border-border px-4">
            <p className="min-w-0 flex-1 truncate text-3xs text-muted-foreground">
              {dirty ? <T>You have unsaved changes.</T> : null}
            </p>
            <Button size="sm" variant="ghost-muted" onClick={requestClose}>
              <T>Close</T>
            </Button>
            {dirty ? (
              <Button size="sm" onClick={save}>
                <CheckIcon className="size-3.5" />
                <T>Save</T>
              </Button>
            ) : null}
          </footer>
        </WorkspaceWindow>
      </DialogPopup>
    </Dialog>
  );
}
