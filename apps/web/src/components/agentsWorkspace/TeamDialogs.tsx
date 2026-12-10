import { T, useGT } from "gt-react";
import { PlusIcon, XIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import type { ProviderOption } from "./agentForm";
import { TeamMemberPicker } from "./TeamMemberPicker";
import { AgentAvatar, SegmentedTabs } from "./WorkspaceChrome";
import type { TeamMemberEntry } from "./teamDraft";
import { ROLE_COLORS, type WorkspaceAgent } from "./types";

/** Adds agents to a team that already exists; new members report to the team's deputy. */
export function AddTeamMembersDialog({
  open,
  onOpenChange,
  teamName,
  agents,
  takenNames = [],
  providerOptions,
  onAdd,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  teamName: string;
  /** Agents that can still join a team: standalone ones, not in any team. */
  agents: ReadonlyArray<WorkspaceAgent>;
  /** Names of the team's current members, so new members never reuse one. */
  takenNames?: ReadonlyArray<string>;
  providerOptions: ReadonlyArray<ProviderOption>;
  onAdd: (members: ReadonlyArray<TeamMemberEntry>) => void;
}) {
  const gt = useGT();
  const [members, setMembers] = useState<ReadonlyArray<TeamMemberEntry>>([]);

  const close = (next: boolean) => {
    if (!next) setMembers([]);
    onOpenChange(next);
  };

  const describe = (member: TeamMemberEntry) => {
    if (member.kind === "harness") {
      return { name: member.name, color: member.color, avatar: undefined };
    }
    const agent = agents.find((candidate) => candidate.id === member.agentId);
    return {
      name: agent?.name ?? gt("Missing agent"),
      color: agent?.color ?? ROLE_COLORS[0]!,
      avatar: agent?.avatar,
    };
  };

  return (
    <Dialog open={open} onOpenChange={close}>
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{gt("Add agents to {team}", { team: teamName })}</DialogTitle>
          <DialogDescription>
            <T>New members report to the team's manager. Roles, skills and MCP can be set later.</T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {members.length === 0 ? null : (
            <div className="flex flex-wrap gap-1.5">
              {members.map((member) => {
                const info = describe(member);
                return (
                  <span
                    key={member.key}
                    className="inline-flex items-center gap-1.5 rounded-full border border-border bg-card/60 py-0.5 ps-0.5 pe-1 text-2xs"
                  >
                    <AgentAvatar
                      name={info.name}
                      color={info.color}
                      avatar={info.avatar}
                      size="sm"
                    />
                    <span className="max-w-32 truncate">{info.name}</span>
                    <button
                      type="button"
                      aria-label={gt("Remove {name}", { name: info.name })}
                      className="grid size-4 place-items-center rounded-full text-muted-foreground hover:bg-accent hover:text-foreground"
                      onClick={() =>
                        setMembers(members.filter((entry) => entry.key !== member.key))
                      }
                    >
                      <XIcon className="size-3" />
                    </button>
                  </span>
                );
              })}
            </div>
          )}
          <TeamMemberPicker
            agents={agents}
            providerOptions={providerOptions}
            members={members}
            onChange={setMembers}
            takenNames={takenNames}
          />
        </DialogPanel>
        <DialogFooter>
          <Button size="sm" variant="ghost-muted" onClick={() => close(false)}>
            <T>Cancel</T>
          </Button>
          <Button
            size="sm"
            disabled={members.length === 0}
            onClick={() => {
              onAdd(members);
              close(false);
            }}
          >
            <PlusIcon className="size-3.5" />
            {members.length > 1
              ? gt("Add {count} agents", { count: members.length })
              : gt("Add agent")}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

/**
 * A larger window around the drag-and-drop workflow canvas for one team: drag agents to arrange
 * them, toggle Connect and drag from one agent to another to add a link, click a link to remove it.
 */
export function WorkflowDesignerDialog({
  open,
  onOpenChange,
  teamName,
  children,
  mermaid,
  checks,
  dirty,
  onSave,
  onDiscard,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  teamName: string;
  /** The workflow changed since the designer opened. */
  dirty: boolean;
  /** Keeps the changes and closes. */
  onSave: () => void;
  /** Puts the workflow back as it was when the designer opened, and closes. */
  onDiscard: () => void;
  /** The drag-and-drop designer. */
  children: ReactNode;
  /** The Mermaid code editor for the same workflow. */
  mermaid: ReactNode;
  /** Workflow check results for the team, shown under the tabs. */
  checks?: ReactNode;
}) {
  const gt = useGT();
  const [view, setView] = useState<"designer" | "mermaid">("designer");
  // "close": X, Escape or a click outside with unsaved changes; "cancel": the Cancel button.
  const [confirm, setConfirm] = useState<"close" | "cancel" | null>(null);
  const requestOpenChange = (next: boolean) => {
    if (next || !dirty) {
      onOpenChange(next);
      return;
    }
    setConfirm("close");
  };
  return (
    <>
      <Dialog open={open} onOpenChange={requestOpenChange}>
        <DialogPopup
          variant="work-window-large"
          bottomStickOnMobile={false}
          className="flex flex-col"
        >
          {/* A compact header so the canvas gets the room; the how-to sits in the designer toolbar. */}
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 pt-3 pb-2 pe-12">
            <DialogTitle size="compact">
              {gt("Design workflow · {team}", { team: teamName })}
            </DialogTitle>
            <DialogDescription className="sr-only">
              {view === "designer" ? (
                <T>
                  Drag agents to arrange them. Turn on Connect, then drag from one agent to another
                  to link them; click a link to remove it.
                </T>
              ) : (
                <T>
                  Write the workflow as a Mermaid flowchart, or ask the deputy to write it, then
                  apply it to the canvas.
                </T>
              )}
            </DialogDescription>
            <SegmentedTabs
              className="w-52"
              value={view}
              onChange={setView}
              tabs={[
                { id: "designer", label: gt("Designer") },
                { id: "mermaid", label: gt("Mermaid") },
              ]}
            />
            {checks === undefined ? null : <div className="basis-full text-3xs">{checks}</div>}
          </div>
          <div className="mx-2 mb-2 flex min-h-0 flex-1 overflow-hidden rounded-lg border border-foreground/20">
            {view === "designer" ? children : mermaid}
          </div>
          <div className="flex items-center gap-2 border-t border-border px-4 py-2.5">
            <p className="min-w-0 flex-1 truncate text-3xs text-muted-foreground">
              {dirty ? gt("You have unsaved changes to the workflow.") : gt("No changes yet.")}
            </p>
            <Button
              size="sm"
              variant="outline"
              onClick={() => (dirty ? setConfirm("cancel") : onOpenChange(false))}
            >
              <T>Cancel</T>
            </Button>
            <Button size="sm" onClick={onSave}>
              <T>Save</T>
            </Button>
          </div>
        </DialogPopup>
      </Dialog>
      <AlertDialog
        open={confirm !== null}
        onOpenChange={(next) => {
          if (!next) setConfirm(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {confirm === "cancel"
                ? gt("Discard your workflow changes?")
                : gt("Save your workflow changes?")}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {confirm === "cancel"
                ? gt(
                    "The links, layout and members you changed in {team} since opening the designer go back to how they were. This can't be undone.",
                    { team: teamName },
                  )
                : gt(
                    "You changed the workflow of {team}. Save keeps the changes; Discard puts it back to how it was when you opened the designer.",
                    { team: teamName },
                  )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Keep editing</T>
            </AlertDialogClose>
            <Button
              variant={confirm === "cancel" ? "destructive" : "outline"}
              onClick={() => {
                setConfirm(null);
                onDiscard();
              }}
            >
              <T>Discard changes</T>
            </Button>
            {confirm === "close" ? (
              <Button
                onClick={() => {
                  setConfirm(null);
                  onSave();
                }}
              >
                <T>Save</T>
              </Button>
            ) : null}
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </>
  );
}
