import { T, useGT, useMessages } from "gt-react";
import { PlusIcon, SearchIcon, StarIcon, UsersIcon } from "lucide-react";
import { useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { AgentAvatar, StatusDot, StatusPill } from "./WorkspaceChrome";
import type { AgentStatus } from "./types";
import { workspaceTemplates, type WorkspaceTemplate } from "./workspaceTemplates";

export interface ConversationRow {
  readonly key: string;
  readonly kind: "agent" | "group";
  readonly id: string;
  readonly name: string;
  readonly subtitle: string;
  readonly color: string;
  readonly status: AgentStatus;
  readonly favorite: boolean;
}

type ConversationFilter = "all" | "individual" | "groups";

export function AgentsConversationList({
  rows,
  selectedKey,
  onSelect,
  onNewAgent,
  onNewTeam,
  onUseTemplate,
  onViewAllTemplates,
}: {
  rows: ReadonlyArray<ConversationRow>;
  selectedKey: string | null;
  onSelect: (row: ConversationRow) => void;
  onNewAgent: () => void;
  onNewTeam: () => void;
  onUseTemplate: (template: WorkspaceTemplate) => void;
  onViewAllTemplates: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<ConversationFilter>("all");
  const rowRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const needle = query.trim().toLowerCase();
  const visible = rows.filter((row) => {
    if (filter === "individual" && row.kind !== "agent") return false;
    if (filter === "groups" && row.kind !== "group") return false;
    if (needle.length === 0) return true;
    return row.name.toLowerCase().includes(needle) || row.subtitle.toLowerCase().includes(needle);
  });

  const focusRow = (index: number) => {
    const clamped = Math.max(0, Math.min(visible.length - 1, index));
    rowRefs.current[clamped]?.focus();
  };

  return (
    <aside className="flex w-[300px] shrink-0 flex-col border-e border-border bg-background">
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
          <div className="flex items-center gap-1">
            <Button
              aria-label={gt("New team")}
              size="icon-sm"
              variant="outline"
              onClick={onNewTeam}
            >
              <UsersIcon className="size-4" />
            </Button>
          </div>
        </div>
        <Button className="w-full" size="sm" variant="default" onClick={onNewAgent}>
          <PlusIcon className="size-3.5" />
          <T>New Agent</T>
        </Button>
        <InputGroup>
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
        <div className="flex items-center gap-0.5 rounded-lg bg-muted/60 p-0.5">
          {(
            [
              ["all", gt("All")],
              ["individual", gt("Individual")],
              ["groups", gt("Groups")],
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
              <button
                key={row.key}
                ref={(node) => {
                  rowRefs.current[index] = node;
                }}
                type="button"
                aria-current={selected ? "true" : undefined}
                className={cn(
                  "mb-0.5 flex w-full items-center gap-2.5 rounded-lg px-2 py-2 text-left transition-colors",
                  selected ? "bg-accent" : "hover:bg-accent/60",
                )}
                onClick={() => onSelect(row)}
              >
                <AgentAvatar name={row.name} color={row.color} square={row.kind === "group"} />
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1">
                    <span className="truncate text-xs font-medium text-foreground">{row.name}</span>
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
            );
          })
        )}
      </div>

      <div className="border-t border-border p-2.5">
        <div className="mb-2 flex items-center justify-between">
          <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
            <T>Templates</T>
          </p>
          <button
            type="button"
            className="text-3xs font-medium text-primary hover:underline"
            onClick={onViewAllTemplates}
          >
            <T>View all →</T>
          </button>
        </div>
        <div className="space-y-1">
          {workspaceTemplates.slice(0, 2).map((template) => (
            <button
              key={template.id}
              type="button"
              className="flex w-full items-start gap-2 rounded-lg border border-border/70 bg-card/50 px-2 py-1.5 text-left transition-colors hover:bg-accent/60"
              onClick={() => onUseTemplate(template)}
            >
              <AgentAvatar
                name={messages(template.name)}
                color={template.color}
                size="sm"
                square={template.kind === "team"}
              />
              <span className="min-w-0">
                <span className="block truncate text-3xs font-medium text-foreground">
                  {messages(template.name)}
                </span>
                <span className="block truncate text-4xs text-muted-foreground">
                  {messages(template.description)}
                </span>
              </span>
            </button>
          ))}
        </div>
        <p className="mt-2 text-center text-4xs text-muted-foreground">
          <T>Open a template to prefill a new agent or team.</T>
        </p>
      </div>
    </aside>
  );
}
