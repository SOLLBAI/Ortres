import { T, useGT } from "gt-react";
import {
  AtSignIcon,
  ChevronRightIcon,
  ListChecksIcon,
  PaperclipIcon,
  SendIcon,
  SmileIcon,
} from "lucide-react";
import { useRef, useState } from "react";

import { Button } from "../ui/button";
import { AgentAvatar } from "./WorkspaceChrome";
import type { WorkspaceAgent, WorkspaceMessage } from "./types";
import { routeMention } from "./workspaceChat";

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
}: {
  members: ReadonlyArray<WorkspaceAgent>;
  leader: WorkspaceAgent | null;
  messages: ReadonlyArray<WorkspaceMessage>;
  onSendMessage: (text: string) => void;
  onOpenTasks: () => void;
  onOpenAgent: (agentId: string) => void;
}) {
  const gt = useGT();
  const [draft, setDraft] = useState("");
  const [mentionOpen, setMentionOpen] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);

  const mentionTarget = routeMention(draft, members, leader?.id ?? null);
  const byId = new Map(members.map((member) => [member.id, member]));

  const send = () => {
    const text = draft.trim();
    if (text.length === 0) return;
    onSendMessage(text);
    setDraft("");
    setMentionOpen(false);
  };

  const insertMention = (member: WorkspaceAgent) => {
    setDraft((current) => `${current}${current.length > 0 ? " " : ""}@${member.name} `);
    setMentionOpen(false);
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
          messages.map((message) => {
            const sender = message.senderId ? (byId.get(message.senderId) ?? null) : null;
            const recipient = message.recipientId ? (byId.get(message.recipientId) ?? null) : null;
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
                  <div className="mt-0.5 rounded-2xl rounded-tl-sm border border-border bg-card px-3 py-2 text-xs">
                    {message.text}
                  </div>
                </div>
              </div>
            );
          })
        )}
      </div>

      <div className="relative shrink-0 border-t border-border p-2.5">
        {mentionOpen ? (
          <div className="absolute bottom-full left-2.5 z-10 mb-1 w-64 rounded-lg border border-border bg-popover p-1 shadow-md">
            <p className="px-2 py-1 text-4xs uppercase tracking-widest text-muted-foreground">
              <T>Mention an agent</T>
            </p>
            {members.map((member) => (
              <button
                key={member.id}
                type="button"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-accent"
                onClick={() => insertMention(member)}
              >
                <AgentAvatar name={member.name} color={member.color} size="sm" />
                <span className="min-w-0 flex-1 truncate">{member.name}</span>
                <span className="truncate text-4xs text-muted-foreground">{member.role}</span>
              </button>
            ))}
          </div>
        ) : null}

        <div className="flex items-end gap-1 rounded-xl border border-border bg-background p-1.5 focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring/40">
          <Button
            aria-label={gt("Attach a file")}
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
          <Button
            aria-label={gt("Mention an agent")}
            aria-pressed={mentionOpen}
            size="icon-sm"
            variant="ghost"
            onClick={() => setMentionOpen((open) => !open)}
          >
            <AtSignIcon className="size-4" />
          </Button>
          <textarea
            rows={1}
            value={draft}
            placeholder={gt("Message the team…")}
            className="max-h-28 min-h-8 flex-1 resize-none bg-transparent px-1 py-1.5 text-xs outline-none placeholder:text-muted-foreground"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                send();
              }
            }}
          />
          <Button
            aria-label={gt("Insert emoji")}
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
            disabled={draft.trim().length === 0}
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
