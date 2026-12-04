import { T, useGT } from "gt-react";
import {
  ChevronRightIcon,
  ListChecksIcon,
  PaperclipIcon,
  SendIcon,
  SmileIcon,
  WorkflowIcon,
} from "lucide-react";
import { useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { extractMermaidBlock } from "./workflowMermaid";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent, WorkspaceMessage } from "./types";
import { isGroupVisibleMessage } from "./groupChat";
import { activeMention, insertMentionAt, mentionCandidates, routeMention } from "./workspaceChat";

function formatTime(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

export function TeamChat({
  members,
  leader,
  messages,
  onSendMessage,
  onOpenTasks,
  onOpenAgent,
  onApplyMermaid,
  readOnly = false,
}: {
  members: ReadonlyArray<WorkspaceAgent>;
  leader: WorkspaceAgent | null;
  messages: ReadonlyArray<WorkspaceMessage>;
  onSendMessage: (text: string) => void;
  onOpenTasks: () => void;
  onOpenAgent: (agentId: string) => void;
  /** A team member replied with a ```mermaid workflow; apply it to the team's canvas. */
  onApplyMermaid?: ((code: string) => void) | undefined;
  readOnly?: boolean;
}) {
  const gt = useGT();
  const [draft, setDraft] = useState("");
  // The "@…" typed at the caret; the member list follows it like a chat app's mention picker.
  const [typedMention, setTypedMention] = useState<{ start: number; query: string } | null>(null);
  const [highlight, setHighlight] = useState(0);
  const fileRef = useRef<HTMLInputElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

  const mentionTarget = routeMention(draft, members, leader?.id ?? null);
  const byId = new Map(members.map((member) => [member.id, member]));
  // Work stays in the agent session: the group only shows the request and its one final answer.
  const visibleMessages = messages.filter(isGroupVisibleMessage);
  const messageById = new Map(messages.map((message) => [message.id, message]));

  const send = () => {
    if (readOnly) return;
    const text = draft.trim();
    if (text.length === 0) return;
    onSendMessage(text);
    setDraft("");
  };

  const candidates =
    typedMention !== null ? mentionCandidates(members, typedMention.query) : members;
  const pickerOpen = typedMention !== null && candidates.length > 0;

  const syncMention = (text: string, caret: number) => {
    const next = activeMention(text, caret);
    setTypedMention(next);
    if (next !== null) setHighlight(0);
  };

  const insertMention = (member: WorkspaceAgent) => {
    let base = draft;
    let mention = typedMention;
    if (mention === null) {
      // Picked from the @ button: add an "@" at the caret (after a space) and fill it in.
      const caret = inputRef.current?.selectionStart ?? draft.length;
      const prefix = caret > 0 && !/\s/u.test(draft[caret - 1]!) ? " @" : "@";
      base = `${draft.slice(0, caret)}${prefix}${draft.slice(caret)}`;
      mention = { start: caret + prefix.length - 1, query: "" };
    }
    const result = insertMentionAt(base, mention, member.name);
    setDraft(result.text);
    setTypedMention(null);
    requestAnimationFrame(() => {
      const input = inputRef.current;
      if (input === null) return;
      input.focus();
      input.setSelectionRange(result.caret, result.caret);
    });
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="scrollbar-gutter-both min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3">
        {messages.length === 0 ? (
          <div className="grid h-full place-items-center text-center">
            <div>
              <ListChecksIcon className="mx-auto size-7 text-muted-foreground" />
              <p className="mt-2 text-xs font-medium">
                <T>No messages yet</T>
              </p>
              <p className="mt-1 max-w-64 text-3xs leading-relaxed text-muted-foreground">
                <T>
                  Message the team to assign work. Mention an agent with @ to route it directly.
                </T>
              </p>
            </div>
          </div>
        ) : (
          visibleMessages.map((message) => {
            const sender = message.senderId ? (byId.get(message.senderId) ?? null) : null;
            const recipient = message.recipientId ? (byId.get(message.recipientId) ?? null) : null;
            const repliedTo =
              message.replyToId === undefined ? undefined : messageById.get(message.replyToId);
            if (message.role === "system") {
              return (
                <p key={message.id} className="text-center text-4xs text-muted-foreground">
                  {message.text}
                </p>
              );
            }
            if (message.role === "user") {
              return (
                <div key={message.id} className="flex justify-end">
                  <div className="max-w-[78%]">
                    <div className="rounded-2xl rounded-br-sm bg-primary px-3 py-2 text-xs text-primary-foreground">
                      {message.kind === "task" ? (
                        <button
                          type="button"
                          className="flex w-full items-start gap-2 text-left"
                          onClick={onOpenTasks}
                        >
                          <ListChecksIcon className="mt-0.5 size-3.5 shrink-0" />
                          <span className="min-w-0 flex-1">{message.text}</span>
                          <ChevronRightIcon className="mt-0.5 size-3 shrink-0 opacity-70" />
                        </button>
                      ) : (
                        message.text
                      )}
                    </div>
                    {recipient !== null ? (
                      <p className="mt-0.5 text-end text-4xs text-muted-foreground">
                        {gt("to @{name}", { name: recipient.name })}
                      </p>
                    ) : null}
                  </div>
                </div>
              );
            }
            if (message.kind === "task") {
              return (
                <button
                  key={message.id}
                  type="button"
                  className="flex w-full max-w-[85%] items-start gap-2 rounded-xl border border-border bg-card px-3 py-2 text-left shadow-xs transition-colors hover:bg-accent/60"
                  onClick={onOpenTasks}
                >
                  <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary">
                    <ListChecksIcon className="size-4" />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block text-4xs font-medium uppercase tracking-widest text-muted-foreground">
                      <T>Task assigned</T>
                    </span>
                    <span className="mt-0.5 block text-xs">{message.text}</span>
                  </span>
                  <ChevronRightIcon className="mt-1 size-3.5 shrink-0 text-muted-foreground" />
                </button>
              );
            }
            return (
              <div key={message.id} className="flex max-w-[85%] items-start gap-2">
                <button
                  type="button"
                  aria-label={sender ? gt("Open {name}", { name: sender.name }) : undefined}
                  onClick={() => {
                    if (sender !== null) onOpenAgent(sender.id);
                  }}
                >
                  <AgentAvatar
                    name={sender?.name ?? "Agent"}
                    color={sender?.color ?? "var(--primary)"}
                    avatar={sender?.avatar}
                    size="sm"
                  />
                </button>
                <div className="min-w-0">
                  <div className="flex items-baseline gap-1.5">
                    <span className="truncate text-3xs font-semibold">
                      {sender?.name ?? gt("Agent")}
                    </span>
                    <span className="text-4xs text-muted-foreground">{formatTime(message.at)}</span>
                  </div>
                  {repliedTo === undefined ? null : (
                    <div className="mt-1 line-clamp-2 rounded-lg border-s-2 border-primary/40 bg-background/70 px-2 py-1 text-4xs text-muted-foreground">
                      {repliedTo.text}
                    </div>
                  )}
                  <div className="mt-0.5 rounded-2xl rounded-tl-sm border border-border bg-card px-3 py-2 text-xs">
                    <span className="whitespace-pre-wrap">{message.text}</span>
                  </div>
                  {onApplyMermaid !== undefined && extractMermaidBlock(message.text) !== null ? (
                    <Button
                      size="xs"
                      variant="outline"
                      className="mt-1"
                      onClick={() => onApplyMermaid(extractMermaidBlock(message.text)!)}
                    >
                      <WorkflowIcon className="size-3.5" />
                      <T>Apply workflow</T>
                    </Button>
                  ) : null}
                </div>
              </div>
            );
          })
        )}
      </div>

      <div className="relative shrink-0 border-t border-border p-2.5">
        {pickerOpen ? (
          <div
            role="listbox"
            className="absolute bottom-full left-2.5 z-10 mb-1 max-h-64 w-72 overflow-y-auto rounded-lg border border-border bg-popover p-1 shadow-md"
          >
            <p className="px-2 py-1 text-4xs uppercase tracking-widest text-muted-foreground">
              <T>Mention an agent</T>
            </p>
            {candidates.map((member, index) => (
              <button
                key={member.id}
                type="button"
                role="option"
                aria-selected={index === highlight}
                className={cn(
                  "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-accent",
                  index === highlight && "bg-accent",
                )}
                // Keep focus in the composer so typing continues after picking.
                onMouseDown={(event) => event.preventDefault()}
                onMouseEnter={() => setHighlight(index)}
                onClick={() => insertMention(member)}
              >
                <AgentAvatar
                  name={member.name}
                  color={member.color}
                  avatar={member.avatar}
                  size="sm"
                />
                <span className="min-w-0 flex-1">
                  <span className="block truncate">{member.name}</span>
                  <span className="block truncate text-4xs text-muted-foreground">
                    {[member.harness || member.providerLabel, member.model]
                      .filter(Boolean)
                      .join(" · ")}
                  </span>
                </span>
              </button>
            ))}
          </div>
        ) : null}

        {readOnly ? (
          <p className="mb-1 rounded-md border border-border bg-muted/40 px-2 py-1 text-3xs text-muted-foreground">
            <T>This team was deleted. Undo to restore it before sending messages.</T>
          </p>
        ) : null}
        <div className="flex items-end gap-1 rounded-xl border border-border bg-background p-1.5 focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring/40">
          <Button
            aria-label={gt("Attach a file")}
            disabled={readOnly}
            size="icon-sm"
            variant="ghost"
            onClick={() => fileRef.current?.click()}
          >
            <PaperclipIcon className="size-4" />
          </Button>
          <input
            ref={fileRef}
            type="file"
            className="hidden"
            onChange={(event) => {
              const file = event.target.files?.[0];
              if (file !== undefined) onSendMessage(gt("Attached {name}", { name: file.name }));
              event.target.value = "";
            }}
          />
          <textarea
            ref={inputRef}
            rows={1}
            value={draft}
            disabled={readOnly}
            placeholder={readOnly ? gt("Read-only") : gt("Message the team…")}
            className="max-h-28 min-h-8 flex-1 resize-none bg-transparent px-1 py-1.5 text-xs outline-none placeholder:text-muted-foreground"
            onChange={(event) => {
              setDraft(event.target.value);
              syncMention(event.target.value, event.target.selectionStart);
            }}
            onSelect={(event) =>
              syncMention(event.currentTarget.value, event.currentTarget.selectionStart)
            }
            onBlur={() => setTypedMention(null)}
            onKeyDown={(event) => {
              if (pickerOpen) {
                if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                  event.preventDefault();
                  const step = event.key === "ArrowDown" ? 1 : -1;
                  setHighlight((index) => (index + step + candidates.length) % candidates.length);
                  return;
                }
                if (event.key === "Enter" || event.key === "Tab") {
                  event.preventDefault();
                  const member = candidates[Math.min(highlight, candidates.length - 1)];
                  if (member !== undefined) insertMention(member);
                  return;
                }
                if (event.key === "Escape") {
                  event.preventDefault();
                  setTypedMention(null);
                  return;
                }
              }
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                send();
              }
            }}
          />
          <Button
            aria-label={gt("Insert emoji")}
            disabled={readOnly}
            size="icon-sm"
            variant="ghost"
            onClick={() => setDraft((current) => `${current}🙂`)}
          >
            <SmileIcon className="size-4" />
          </Button>
          <Button
            aria-label={gt("Send message")}
            size="icon-sm"
            variant="default"
            disabled={readOnly || draft.trim().length === 0}
            onClick={send}
          >
            <SendIcon className="size-4" />
          </Button>
        </div>
        <p className="mt-1 px-1 text-4xs text-muted-foreground">
          {mentionTarget.mention
            ? gt("Routing to @{name}", { name: mentionTarget.mention })
            : leader
              ? gt("Plain messages go to {name}", { name: leader.name })
              : null}
        </p>
      </div>
    </div>
  );
}
