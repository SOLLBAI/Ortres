import { T, useGT } from "gt-react";
import {
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  ChevronUpIcon,
  FolderIcon,
  MoreHorizontalIcon,
  PencilIcon,
  PlusIcon,
  SearchIcon,
  StarIcon,
  Trash2Icon,
  UsersIcon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { Menu, MenuItem, MenuItemLabel, MenuPopup, MenuTrigger } from "../ui/menu";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { AgentAvatar, StatusDot, StatusPill } from "./WorkspaceChrome";
import { TeamSessionsBox } from "./TeamSessionsBox";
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
  readonly lastMessageAt?: string;
  readonly lastMessageRole?: "user" | "agent" | "system";
  /** Teams only: their agents' live sessions, shown in a box under the row. */
  readonly sessions?: ReadonlyArray<TeamSession>;
}

export interface DeletedConversationRow extends ConversationRow {
  readonly deletedAt: string;
}

export interface ProjectChoice {
  readonly key: string;
  readonly title: string;
  readonly subtitle: string;
}

type ConversationFilter = "all" | "unread";

export function AgentsConversationList({
  rows,
  selectedKey,
  onSelect,
  onNewAgent,
  onNewTeam,
  projectChoices,
  selectedProjectKey,
  onSelectProject,
  environmentId,
  onOpenSession,
  onPauseSession,
  onResumeSession,
  deletedRows = [],
  onUndoDelete,
  onEditAgent,
  onDeleteAgent,
  readOnly = false,
}: {
  rows: ReadonlyArray<ConversationRow>;
  selectedKey: string | null;
  onSelect: (row: ConversationRow) => void;
  onNewAgent: () => void;
  onNewTeam: () => void;
  /** Projects whose teams this page can open, when more than one exists. */
  projectChoices?: ReadonlyArray<ProjectChoice>;
  selectedProjectKey?: string;
  onSelectProject?: (key: string) => void;
  /** Where the members' harness sessions live, to show whether each one is running. */
  environmentId?: string | undefined;
  onOpenSession: (agentId: string) => void;
  onPauseSession: (agentId: string) => void;
  onResumeSession: (agentId: string) => void;
  deletedRows?: ReadonlyArray<DeletedConversationRow>;
  onUndoDelete?: ((id: string) => void) | undefined;
  onEditAgent?: ((agentId: string) => void) | undefined;
  onDeleteAgent?: ((row: ConversationRow) => void) | undefined;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<ConversationFilter>("all");
  const [readAt, setReadAt] = useState<Readonly<Record<string, string>>>(() =>
    selectedKey === null ? {} : { [selectedKey]: new Date().toISOString() },
  );
  const rowRefs = useRef<Array<HTMLButtonElement | null>>([]);
  // Teams start expanded, like project folders in the chat sidebar; the row arrow folds one.
  const [collapsedTeams, setCollapsedTeams] = useState<ReadonlySet<string>>(() => new Set());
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

  const needle = query.trim().toLowerCase();
  const visible = rows.filter((row) => {
    if (filter === "unread" && !isUnread(row)) return false;
    if (needle.length === 0) return true;
    return row.name.toLowerCase().includes(needle) || row.subtitle.toLowerCase().includes(needle);
  });

  const focusRow = (index: number) => {
    const clamped = Math.max(0, Math.min(visible.length - 1, index));
    rowRefs.current[clamped]?.focus();
  };

  const projectPicker =
    projectChoices !== undefined &&
    projectChoices.length > 1 &&
    selectedProjectKey !== undefined &&
    onSelectProject !== undefined ? (
      <Menu>
        <MenuTrigger
          render={<Button aria-label={gt("Change project")} size="sm" variant="outline" />}
        >
          <span className="flex min-w-0 items-center gap-1.5">
            <FolderIcon className="size-3.5 shrink-0 text-muted-foreground" />
            <span className="truncate text-xs">
              {projectChoices.find((choice) => choice.key === selectedProjectKey)?.title ??
                gt("No project")}
            </span>
          </span>
          <ChevronDownIcon className="size-3.5 shrink-0 text-muted-foreground" />
        </MenuTrigger>
        <MenuPopup align="start" side="bottom">
          {projectChoices.map((choice) => (
            <MenuItem key={choice.key} onClick={() => onSelectProject(choice.key)}>
              <FolderIcon className="size-3.5" />
              <span className="grid min-w-0 flex-1 text-left">
                <MenuItemLabel>{choice.title}</MenuItemLabel>
                <span className="truncate text-3xs text-muted-foreground">{choice.subtitle}</span>
              </span>
              {choice.key === selectedProjectKey ? <CheckIcon className="size-3.5" /> : null}
            </MenuItem>
          ))}
        </MenuPopup>
      </Menu>
    ) : null;

  return (
    <aside className="flex w-full shrink-0 flex-col border-e border-border bg-background md:w-[300px]">
      <div className="space-y-2.5 border-b border-border p-3">
        <div className="flex items-center justify-between gap-2">
          <div className="min-w-0">
            <h1 className="truncate text-sm font-semibold">
              <T>My Agents</T>
            </h1>
            <p className="truncate text-3xs text-muted-foreground">
              <T>Teams and specialists in this workspace</T>
            </p>
          </div>
        </div>
        {projectPicker}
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
        className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-1.5"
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
        {visible.length === 0 ? (
          <div className="px-2 py-8 text-center">
            <UsersIcon className="mx-auto size-6 text-muted-foreground" />
            <p className="mt-2 text-xs font-medium">
              {rows.length === 0 ? <T>No agents yet</T> : <T>No agents match</T>}
            </p>
            <p className="mt-1 text-3xs leading-relaxed text-muted-foreground">
              <T>Create an agent or start from a template below.</T>
            </p>
          </div>
        ) : (
          visible.map((row, index) => {
            const selected = selectedKey === row.key;
            return (
              <div key={row.key} className="group/row relative">
                <button
                  ref={(node) => {
                    rowRefs.current[index] = node;
                  }}
                  type="button"
                  aria-current={selected ? "true" : undefined}
                  className={cn(
                    "mb-0.5 flex w-full items-center gap-2.5 rounded-lg px-2 py-2 pe-9 text-left transition-colors",
                    selected ? "bg-accent" : "hover:bg-accent/60",
                  )}
                  onClick={() => {
                    setReadAt((current) => ({ ...current, [row.key]: new Date().toISOString() }));
                    onSelect(row);
                  }}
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
                        <StarIcon className="size-2.5 shrink-0 fill-current text-primary" />
                      ) : null}
                    </span>
                    <span className="block truncate text-3xs text-muted-foreground">
                      {row.subtitle}
                    </span>
                  </span>
                  {row.kind === "group" ? (
                    <StatusPill status={row.status} />
                  ) : (
                    <StatusDot status={row.status} />
                  )}
                </button>
                {row.kind === "agent" &&
                onEditAgent !== undefined &&
                onDeleteAgent !== undefined ? (
                  <div className="absolute end-1.5 top-1/2 -translate-y-1/2 opacity-0 transition-opacity group-focus-within/row:opacity-100 group-hover/row:opacity-100 pointer-coarse:opacity-100">
                    <Menu>
                      <MenuTrigger
                        render={
                          <Button
                            aria-label={gt("Actions for {name}", { name: row.name })}
                            size="icon-sm"
                            variant="ghost"
                          />
                        }
                      >
                        <MoreHorizontalIcon className="size-4" />
                      </MenuTrigger>
                      <MenuPopup align="end" side="bottom">
                        <MenuItem onClick={() => onEditAgent(row.id)}>
                          <PencilIcon className="size-3.5" />
                          <MenuItemLabel>{gt("Edit agent")}</MenuItemLabel>
                        </MenuItem>
                        <MenuItem
                          disabled={row.groupId !== null}
                          title={
                            row.groupId !== null
                              ? gt("Remove this agent from its team first")
                              : undefined
                          }
                          variant="destructive"
                          onClick={() => onDeleteAgent(row)}
                        >
                          <Trash2Icon className="size-3.5" />
                          <span className="grid min-w-0 text-left">
                            <MenuItemLabel>{gt("Delete agent")}</MenuItemLabel>
                            {row.groupId !== null ? (
                              <span className="text-3xs text-muted-foreground">
                                {gt("Remove this agent from its team first")}
                              </span>
                            ) : null}
                          </span>
                        </MenuItem>
                      </MenuPopup>
                    </Menu>
                  </div>
                ) : null}
                {row.kind === "group" && row.sessions !== undefined && row.sessions.length > 0 ? (
                  <div className="absolute end-1.5 top-3.5">
                    <Button
                      aria-expanded={!collapsedTeams.has(row.key)}
                      aria-label={
                        collapsedTeams.has(row.key)
                          ? gt("Show {name}'s sessions", { name: row.name })
                          : gt("Hide {name}'s sessions", { name: row.name })
                      }
                      size="icon-xs"
                      variant="ghost-muted"
                      onClick={() =>
                        setCollapsedTeams((current) => {
                          const next = new Set(current);
                          if (next.has(row.key)) next.delete(row.key);
                          else next.add(row.key);
                          return next;
                        })
                      }
                    >
                      {collapsedTeams.has(row.key) ? (
                        <ChevronRightIcon className="size-3.5" />
                      ) : (
                        <ChevronDownIcon className="size-3.5" />
                      )}
                    </Button>
                  </div>
                ) : null}
                {row.sessions === undefined || collapsedTeams.has(row.key) ? null : (
                  <TeamSessionsBox
                    sessions={row.sessions}
                    environmentId={environmentId}
                    onOpen={onOpenSession}
                    onPause={onPauseSession}
                    onResume={onResumeSession}
                    readOnly={readOnly}
                  />
                )}
              </div>
            );
          })
        )}
      </div>
      {deletedRows.length === 0 ? null : (
        // Pinned under the list, folded by default: deleted teams wait here until they purge.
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
