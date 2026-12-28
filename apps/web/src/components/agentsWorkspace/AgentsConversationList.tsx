import type { EnvironmentThreadShell } from "@ortres/client-runtime/state/models";
import type { ContextMenuItem, ContextMenuSource } from "@ortres/contracts";
import { T, useGT } from "gt-react";
import {
  ChevronDownIcon,
  ChevronRightIcon,
  ChevronUpIcon,
  Pin as PinIcon,
  PlusIcon,
  SearchIcon,
  Trash2Icon,
  UsersIcon,
} from "lucide-react";
import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";

import { contextMenuSourceOf, openContextMenuFromKeyboard } from "~/contextMenuSource";
import { readLocalApi } from "~/localApi";
import { useQuietThreadShells } from "~/state/entities";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { AgentAvatar, StatusDot } from "./WorkspaceChrome";
import { AgentSessionList } from "./AgentSessionList";
import { agentSessionThreads } from "./agentSessions";
import { TeamSessionsBox } from "./TeamSessionsBox";
import { partitionPinnedRows } from "./conversationRows";
import { cancelLongPress, consumeLongPress, startLongPress } from "./longPressContextMenu";
import {
  deletionRemainingMs,
  formatDeletionCountdown,
  isGroupDeletionExpired,
} from "./teamDeletion";
import type { AgentStatus } from "./types";
import type { TeamSession } from "./workspaceChat";

export interface ConversationRow {
  readonly key: string;
  readonly kind: "agent" | "group";
  readonly id: string;
  readonly name: string;
  readonly subtitle: string;
  readonly color: string;
  /** A custom avatar: an emoji, text, or image source shown in a circle. */
  readonly avatar?: string | undefined;
  readonly status: AgentStatus;
  readonly favorite: boolean;
  /** Agents only: the team they belong to, or null when standalone. */
  readonly groupId: string | null;
  /** Teams only: whether this viewer leads the team, so it can open its settings. */
  readonly editable?: boolean;
  readonly lastMessageAt?: string;
  readonly lastMessageRole?: "user" | "agent" | "system";
  /** The live sessions of a team's agents, or of a lone agent, shown in a box under the row. */
  readonly sessions?: ReadonlyArray<TeamSession>;
  /** Set for a team or agent of another folder: opening it switches the page to that project. */
  readonly projectKey?: string;
  /** Lone agents: the profile its sessions start with, which lists them under the row. */
  readonly profileId?: string | undefined;
}

export interface DeletedConversationRow extends ConversationRow {
  readonly deletedAt: string;
}

type ConversationFilter = "all" | "unread" | "needs-you";

type RowMenuAction =
  | "open"
  | "overview"
  | "edit"
  | "pin"
  | "unpin"
  | "sessions"
  | "delete"
  | "dissolve";

/** Where the list was scrolled to, kept while the app runs. */
let listScrollTop = 0;

/** Rows whose sessions box was toggled from its default, kept while the app runs. */
let toggledSessionsMemory: ReadonlySet<string> = new Set();

/** A row's id without its folder prefix: the same team keeps its toggle in either folder. */
function sessionsToggleKey(row: ConversationRow): string {
  return `${row.kind}:${row.id}`;
}

export function AgentsConversationList({
  rows,
  selectedKey,
  onSelect,
  onNewAgent,
  onNewTeam,
  environmentId,
  onOpenSession,
  onPauseSession,
  onResumeSession,
  deletedRows = [],
  onUndoDelete,
  onEditAgent,
  onDeleteAgent,
  onPinRow,
  onOpenOverview,
  onEditTeam,
  onDissolveTeam,
  onRemoveFromTeam,
  projectTitle = () => null,
  selectedSessionThreadId = null,
  onOpenAgentSession,
  onNewAgentSession,
  readOnly = false,
}: {
  rows: ReadonlyArray<ConversationRow>;
  selectedKey: string | null;
  onSelect: (row: ConversationRow) => void;
  onNewAgent: () => void;
  onNewTeam: () => void;
  /** Where the members' harness sessions live, to show whether each one is running. */
  environmentId?: string | undefined;
  onOpenSession: (agentId: string) => void;
  onPauseSession: (agentId: string) => void;
  onResumeSession: (agentId: string) => void;
  deletedRows?: ReadonlyArray<DeletedConversationRow>;
  onUndoDelete?: ((id: string) => void) | undefined;
  onEditAgent?: ((agentId: string) => void) | undefined;
  onDeleteAgent?: ((row: ConversationRow) => void) | undefined;
  onPinRow?: ((row: ConversationRow) => void) | undefined;
  onOpenOverview?: ((row: ConversationRow) => void) | undefined;
  onEditTeam?: ((row: ConversationRow) => void) | undefined;
  onDissolveTeam?: ((row: ConversationRow) => void) | undefined;
  onRemoveFromTeam?: ((agentId: string) => void) | undefined;
  /** The folder a session runs in, shown on its row. */
  projectTitle?: (shell: EnvironmentThreadShell) => string | null;
  /** The agent session open in the main pane, to mark its row. */
  selectedSessionThreadId?: string | null;
  onOpenAgentSession?: ((row: ConversationRow, shell: EnvironmentThreadShell) => void) | undefined;
  /** Opens a blank chat that starts a new session with this agent. */
  onNewAgentSession?: ((row: ConversationRow) => void) | undefined;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<ConversationFilter>("all");
  const [readAt, setReadAt] = useState<Readonly<Record<string, string>>>(() =>
    selectedKey === null ? {} : { [selectedKey]: new Date().toISOString() },
  );
  const rowRefs = useRef<Array<HTMLButtonElement | null>>([]);
  // The page remounts on a folder switch; the list comes back where it was scrolled to.
  const scrollRef = useRef<HTMLDivElement | null>(null);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- puts the scroll container (a DOM node) back where it was before the remount
  useLayoutEffect(() => {
    if (scrollRef.current !== null) scrollRef.current.scrollTop = listScrollTop;
  }, []);
  // Teams start expanded, like project folders in the chat sidebar; the row arrow folds one.
  // Rows whose sessions were toggled from their default: teams start open, agents start folded.
  // Kept across the page's remount on a folder switch, by the row's own id, so a team left open
  // (or folded) stays that way whichever folder the page is in.
  const [toggledSessions, setToggledSessions] = useState<ReadonlySet<string>>(
    () => toggledSessionsMemory,
  );
  // A lone agent's row is its main chat, so only its work sessions nest under it.
  const loneAgent = (row: ConversationRow) => row.kind === "agent" && row.groupId === null;
  const sessionsHidden = (row: ConversationRow) =>
    toggledSessions.has(sessionsToggleKey(row)) === (row.kind === "group" || loneAgent(row));
  const [now, setNow] = useState(() => Date.now());
  const [deletedOpen, setDeletedOpen] = useState(false);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- countdown follows the stored deletion timestamp, not a timer held in memory
  useEffect(() => {
    if (deletedRows.length === 0) return;
    // oxlint-disable-next-line react/set-state-in-effect -- reset the clock when a deleted team first appears
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [deletedRows.length]);

  const isUnread = (row: ConversationRow) => {
    const seenAt = readAt[row.key];
    return (
      row.key !== selectedKey &&
      row.lastMessageAt !== undefined &&
      row.lastMessageRole !== "user" &&
      (seenAt === undefined || row.lastMessageAt > seenAt)
    );
  };

  const threadShells = useQuietThreadShells();
  const waitingThreadIds = new Set(
    threadShells
      .filter((shell) => shell.hasPendingApprovals || shell.hasPendingUserInput)
      .map((shell) => String(shell.id)),
  );
  // Another folder's agent only opens there, so its sessions are listed in that folder.
  const agentSessionsOf = (row: ConversationRow) =>
    row.kind === "agent" && row.profileId !== undefined && row.projectKey === undefined
      ? agentSessionThreads(threadShells, row.profileId)
      : [];
  const hasSessions = (row: ConversationRow) =>
    loneAgent(row)
      ? agentSessionsOf(row).length > 0
      : row.sessions !== undefined && row.sessions.length > 0;
  const canStartSession = (row: ConversationRow) =>
    !readOnly &&
    onNewAgentSession !== undefined &&
    row.kind === "agent" &&
    row.groupId === null &&
    row.projectKey === undefined;
  const waitsForAnswer = (row: ConversationRow) =>
    (row.sessions?.some(
      (session) => session.threadId !== null && waitingThreadIds.has(session.threadId),
    ) ??
      false) ||
    agentSessionsOf(row).some((shell) => waitingThreadIds.has(String(shell.id)));
  const needsYou = (row: ConversationRow) =>
    waitsForAnswer(row) || (row.sessions?.some((session) => session.status === "failed") ?? false);
  const needsYouCount = rows.filter(needsYou).length;

  const needle = query.trim().toLowerCase();
  const visible = rows.filter((row) => {
    if (filter === "unread" && !isUnread(row)) return false;
    if (filter === "needs-you" && !needsYou(row)) return false;
    if (needle.length === 0) return true;
    return row.name.toLowerCase().includes(needle) || row.subtitle.toLowerCase().includes(needle);
  });

  const focusRow = (index: number) => {
    const clamped = Math.max(0, Math.min(ordered.length - 1, index));
    rowRefs.current[clamped]?.focus();
  };

  const toggleSessions = (row: ConversationRow) => {
    const key = sessionsToggleKey(row);
    setToggledSessions((current) => {
      const next = new Set(current);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      toggledSessionsMemory = next;
      return next;
    });
  };

  const openRow = (row: ConversationRow) => {
    setReadAt((current) => ({ ...current, [row.key]: new Date().toISOString() }));
    onSelect(row);
  };

  const openRowMenu = async (
    row: ConversationRow,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => {
    const api = readLocalApi();
    if (api === undefined) return;
    const items: ContextMenuItem<RowMenuAction>[] = [
      {
        id: "open",
        label: row.kind === "group" ? gt("Open team chat") : gt("Open chat"),
        icon: "message-square",
      },
    ];
    // A row of another folder only opens: its edits belong to that folder's workspace.
    const elsewhere = row.projectKey !== undefined;
    if (row.kind === "group" && !elsewhere) {
      items.push({ id: "overview", label: gt("Team overview"), icon: "settings" });
    }
    if (!readOnly && !elsewhere) {
      if (row.kind === "group" && row.editable === true && onEditTeam !== undefined) {
        items.push({ id: "edit", label: gt("Edit team"), icon: "pencil" });
      } else if (row.kind === "agent" && onEditAgent !== undefined) {
        items.push({ id: "edit", label: gt("Edit agent"), icon: "pencil" });
      }
      if (onPinRow !== undefined) {
        items.push(
          row.favorite
            ? { id: "unpin", label: gt("Unpin"), icon: "pin-off" }
            : { id: "pin", label: gt("Pin to top"), icon: "pin" },
        );
      }
    }
    if (hasSessions(row)) {
      items.push({
        id: "sessions",
        label: sessionsHidden(row) ? gt("Show sessions") : gt("Hide sessions"),
        icon: "chevron-right",
      });
    }
    if (!readOnly && !elsewhere && row.kind === "agent" && onDeleteAgent !== undefined) {
      const blocked = row.groupId !== null;
      items.push({
        id: "delete",
        label: gt("Delete agent"),
        icon: "trash",
        destructive: true,
        separatorBefore: true,
        disabled: blocked,
        ...(blocked ? { detail: gt("Remove it from its team first") } : {}),
      });
    }
    if (!readOnly && !elsewhere && row.kind === "group" && onDissolveTeam !== undefined) {
      items.push({
        id: "dissolve",
        label: gt("Delete team"),
        icon: "trash",
        destructive: true,
        separatorBefore: true,
      });
    }

    const clicked = await api.contextMenu.show(items, position, source);
    if (clicked === null) return;
    switch (clicked) {
      case "open":
        openRow(row);
        return;
      case "overview":
        onOpenOverview?.(row);
        return;
      case "edit":
        if (row.kind === "group") onEditTeam?.(row);
        else onEditAgent?.(row.id);
        return;
      case "pin":
      case "unpin":
        onPinRow?.(row);
        return;
      case "sessions":
        toggleSessions(row);
        return;
      case "delete":
        onDeleteAgent?.(row);
        return;
      case "dissolve":
        onDissolveTeam?.(row);
        return;
    }
  };

  const { pinned, rest } = partitionPinnedRows(visible);
  const ordered = [...pinned, ...rest];

  return (
    <aside className="flex w-full shrink-0 flex-col border-e border-border bg-background md:w-[300px]">
      <div className="space-y-2.5 border-b border-border p-3">
        <div className="flex items-center justify-between gap-2">
          <div className="min-w-0 flex-1">
            <h1 className="truncate text-sm font-semibold">
              <T>My Agents</T>
            </h1>
            <p className="truncate text-3xs text-muted-foreground">
              <T>Teams and specialists in this workspace</T>
            </p>
          </div>
        </div>
        <div className="flex items-center gap-1">
          <InputGroup className="min-w-0 flex-1">
            <InputGroupAddon>
              <SearchIcon className="size-3.5" />
            </InputGroupAddon>
            <InputGroupInput
              size="sm"
              placeholder={gt("Search agents")}
              value={query}
              onValueChange={setQuery}
            />
          </InputGroup>
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  aria-label={gt("New agent")}
                  size="icon-sm"
                  variant="default"
                  disabled={readOnly}
                  onClick={onNewAgent}
                />
              }
            >
              <PlusIcon className="size-4" />
            </TooltipTrigger>
            <TooltipPopup side="bottom">
              <T>New agent</T>
            </TooltipPopup>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  aria-label={gt("New agent team")}
                  size="icon-sm"
                  variant="outline"
                  disabled={readOnly}
                  onClick={onNewTeam}
                />
              }
            >
              <UsersIcon className="size-4" />
            </TooltipTrigger>
            <TooltipPopup side="bottom">
              <T>New agent team</T>
            </TooltipPopup>
          </Tooltip>
        </div>
        <div className="flex items-center gap-0.5 rounded-lg bg-muted/60 p-0.5">
          {(
            [
              ["all", gt("All")],
              ["unread", gt("Unread")],
              [
                "needs-you",
                needsYouCount > 0
                  ? gt("Needs you ({count})", { count: needsYouCount })
                  : gt("Needs you"),
              ],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={cn(
                "flex-1 rounded-md px-2 py-1 text-3xs font-medium transition-colors",
                filter === id
                  ? "bg-background text-foreground shadow-sm"
                  : "text-muted-foreground hover:text-foreground",
              )}
              onClick={() => setFilter(id)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <div
        ref={scrollRef}
        className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-1.5"
        onScroll={(event) => {
          listScrollTop = event.currentTarget.scrollTop;
        }}
        onKeyDown={(event) => {
          const index = rowRefs.current.findIndex((node) => node === document.activeElement);
          if (event.key === "ArrowDown") {
            event.preventDefault();
            focusRow(index + 1);
          } else if (event.key === "ArrowUp") {
            event.preventDefault();
            focusRow(index <= 0 ? visible.length - 1 : index - 1);
          }
        }}
      >
        {rows.length === 0 ? (
          <div className="flex flex-col items-center gap-3 px-3 py-8 text-center">
            <UsersIcon className="size-6 text-muted-foreground" />
            <div className="grid gap-1">
              <p className="text-xs font-medium">
                <T>Start with a team</T>
              </p>
              <p className="text-3xs leading-relaxed text-muted-foreground">
                <T>
                  A team is a few AI agents with one manager. You message the team; the manager
                  splits the work and asks you when it needs a decision.
                </T>
              </p>
            </div>
            {readOnly ? null : (
              <div className="grid w-full gap-1.5">
                <Button size="sm" onClick={onNewTeam}>
                  <T>Create a team</T>
                </Button>
                <Button size="sm" variant="outline" onClick={onNewAgent}>
                  <T>Create one agent</T>
                </Button>
              </div>
            )}
          </div>
        ) : visible.length === 0 ? (
          <div className="px-2 py-8 text-center">
            <UsersIcon className="mx-auto size-6 text-muted-foreground" />
            <p className="mt-2 text-xs font-medium">
              <T>No agents match</T>
            </p>
          </div>
        ) : (
          ordered.map((row, index) => {
            const selected = selectedKey === row.key;
            return (
              <Fragment key={row.key}>
                {index === 0 && pinned.length > 0 ? (
                  <div className="px-2 pb-1 pt-2 text-4xs font-medium uppercase tracking-widest text-muted-foreground">
                    {gt("Pinned")}
                  </div>
                ) : null}
                {index === pinned.length && pinned.length > 0 ? (
                  <div className="mx-1 my-1.5 h-px bg-border" />
                ) : null}
                <div className="group/row relative">
                  <button
                    ref={(node) => {
                      rowRefs.current[index] = node;
                    }}
                    type="button"
                    aria-current={selected ? "true" : undefined}
                    className={cn(
                      "mb-0.5 flex w-full items-center gap-2.5 rounded-lg px-2 py-2 text-left transition-colors",
                      canStartSession(row) ? "pe-16" : hasSessions(row) ? "pe-9" : "pe-2",
                      selected ? "bg-accent" : "hover:bg-accent/60",
                    )}
                    onClick={(event) => {
                      if (consumeLongPress(event.currentTarget)) {
                        event.preventDefault();
                        return;
                      }
                      openRow(row);
                    }}
                    onContextMenu={(event) => {
                      event.preventDefault();
                      void openRowMenu(
                        row,
                        { x: event.clientX, y: event.clientY },
                        contextMenuSourceOf(event),
                      );
                    }}
                    onKeyDown={openContextMenuFromKeyboard}
                    onPointerDown={(event) =>
                      startLongPress(event, (position) => {
                        void openRowMenu(row, position, "mouse");
                      })
                    }
                    onPointerUp={cancelLongPress}
                    onPointerCancel={cancelLongPress}
                    onPointerLeave={cancelLongPress}
                  >
                    <AgentAvatar
                      name={row.name}
                      color={row.color}
                      avatar={row.avatar}
                      square={row.kind === "group"}
                    />
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center gap-1">
                        <span className="truncate text-xs font-medium text-foreground">
                          {row.name}
                        </span>
                        {row.favorite ? (
                          <PinIcon className="size-2.5 shrink-0 fill-current text-primary" />
                        ) : null}
                      </span>
                      <span className="flex min-w-0 items-center gap-1.5 text-3xs text-muted-foreground">
                        {needsYou(row) ? <NeedsYouPill waiting={waitsForAnswer(row)} /> : null}
                        <span className="truncate">{row.subtitle}</span>
                      </span>
                    </span>
                    {needsYou(row) ? null : <StatusDot status={row.status} />}
                  </button>
                  {canStartSession(row) ? (
                    <div className="absolute end-8 top-3.5">
                      <Tooltip>
                        <TooltipTrigger
                          render={
                            <Button
                              aria-label={gt("New session with {name}", { name: row.name })}
                              size="icon-xs"
                              variant="ghost-muted"
                              onClick={() => onNewAgentSession?.(row)}
                            />
                          }
                        >
                          <PlusIcon className="size-3.5" />
                        </TooltipTrigger>
                        <TooltipPopup side="bottom">
                          <T>New session</T>
                        </TooltipPopup>
                      </Tooltip>
                    </div>
                  ) : null}
                  {hasSessions(row) ? (
                    <div className="absolute end-1.5 top-3.5">
                      <Button
                        aria-expanded={!sessionsHidden(row)}
                        aria-label={
                          sessionsHidden(row)
                            ? gt("Show {name}'s sessions", { name: row.name })
                            : gt("Hide {name}'s sessions", { name: row.name })
                        }
                        size="icon-xs"
                        variant="ghost-muted"
                        onClick={() => toggleSessions(row)}
                      >
                        {sessionsHidden(row) ? (
                          <ChevronRightIcon className="size-3.5" />
                        ) : (
                          <ChevronDownIcon className="size-3.5" />
                        )}
                      </Button>
                    </div>
                  ) : null}
                  {row.sessions === undefined || loneAgent(row) || sessionsHidden(row) ? null : (
                    <TeamSessionsBox
                      sessions={row.sessions}
                      teamName={row.name}
                      environmentId={environmentId}
                      // Another folder's session opens its team there; it is only shown here.
                      onOpen={row.projectKey === undefined ? onOpenSession : () => openRow(row)}
                      onPause={onPauseSession}
                      onResume={onResumeSession}
                      onEditAgent={row.projectKey === undefined ? onEditAgent : undefined}
                      onRemoveFromTeam={
                        row.kind === "group" && row.projectKey === undefined
                          ? onRemoveFromTeam
                          : undefined
                      }
                      readOnly={readOnly || row.projectKey !== undefined}
                    />
                  )}
                  {sessionsHidden(row) || onOpenAgentSession === undefined ? null : (
                    <AgentSessionList
                      agentName={row.name}
                      sessions={agentSessionsOf(row)}
                      projectTitle={projectTitle}
                      selectedThreadId={selectedSessionThreadId}
                      onOpen={(shell) => onOpenAgentSession(row, shell)}
                    />
                  )}
                </div>
              </Fragment>
            );
          })
        )}
      </div>
      {deletedRows.length === 0 ? null : (
        // Pinned under the list, folded by default: deleted teams and agents wait here until they purge.
        <div className="shrink-0 border-t border-border p-1.5">
          <button
            type="button"
            aria-expanded={deletedOpen}
            className="flex w-full items-center gap-1.5 rounded-md px-2 py-1.5 text-4xs font-medium uppercase tracking-widest text-muted-foreground hover:bg-accent/60 hover:text-foreground"
            onClick={() => setDeletedOpen((open) => !open)}
          >
            <Trash2Icon className="size-3" />
            <T>Recently deleted</T>
            <span className="tabular-nums">{deletedRows.length}</span>
            <ChevronUpIcon
              className={cn("ms-auto size-3.5 transition-transform", deletedOpen && "rotate-180")}
            />
          </button>
          {deletedOpen ? (
            <div className="mt-1 max-h-56 overflow-y-auto">
              {deletedRows.map((row) => {
                const remaining = deletionRemainingMs(row, now);
                const expired = isGroupDeletionExpired(row, now);
                return (
                  <div
                    key={row.key}
                    className="mb-0.5 flex items-center gap-2 rounded-lg px-2 py-2 opacity-60"
                  >
                    <button
                      type="button"
                      className="flex min-w-0 flex-1 items-center gap-2.5 text-left"
                      // A deleted team still opens read-only; a deleted agent has nothing left
                      // to open until it is restored.
                      disabled={row.kind !== "group"}
                      onClick={() => onSelect(row)}
                    >
                      <AgentAvatar
                        name={row.name}
                        color={row.color}
                        avatar={row.avatar}
                        square={row.kind === "group"}
                      />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-xs font-medium text-foreground">
                          {row.name}
                        </span>
                        <span className="block truncate text-3xs text-muted-foreground">
                          {expired ? (
                            <T>Awaiting permanent deletion</T>
                          ) : (
                            gt("Deletes in {time}", { time: formatDeletionCountdown(remaining) })
                          )}
                        </span>
                      </span>
                    </button>
                    {expired || onUndoDelete === undefined ? null : (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          onUndoDelete(row.id);
                        }}
                      >
                        <T>Undo</T>
                      </Button>
                    )}
                  </div>
                );
              })}
            </div>
          ) : null}
        </div>
      )}
    </aside>
  );
}

/** What the user has to look at: an open question or approval, else a failed member. */
function NeedsYouPill({ waiting }: { waiting: boolean }) {
  return (
    <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-warning/15 px-1.5 text-3xs font-semibold text-warning-foreground">
      <span className="size-1.5 rounded-full bg-warning" />
      {waiting ? <T>Waiting for you</T> : <T>Stuck</T>}
    </span>
  );
}
