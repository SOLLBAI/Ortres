import {
  type EnvironmentId,
  type ProviderDriverKind,
  type ServerProvider,
} from "@ortres/contracts";
import {
  resolveProviderSkillsForCwd,
  resolveProviderSlashCommandsForCwd,
} from "@ortres/client-runtime/providerSkills";
import { T, useGT, useMessages } from "gt-react";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  CheckIcon,
  ChevronRightIcon,
  ListChecksIcon,
  SendIcon,
  Undo2Icon,
  SmileIcon,
  WorkflowIcon,
} from "lucide-react";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";

import ChatMarkdown, { type ChatMarkdownContextReference } from "../ChatMarkdown";

import { detectComposerTrigger, type ComposerTrigger } from "../../composer-logic";
import { clampComposerHeight, COMPOSER_MAX_HEIGHT_PX } from "./composerAutoSize";
import { useRenderedAppearance } from "~/hooks/useTheme";
import { observeResize } from "~/lib/observeResize";
import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import {
  ComposerCommandMenu,
  composerSuggestionOptionId,
  type ComposerCommandItem,
} from "../chat/ComposerCommandMenu";
import { DeferredComposerCommandMenuLayer } from "../chat/ComposerCommandMenuLayer";
import { useComposerMenuItems } from "../chat/useComposerMenuItems";
import { useProviderWorkspaceSnapshotRefresh } from "../chat/useProviderWorkspaceSnapshotRefresh";
import { RuleAddedCard, type ChatTeamRules } from "./RuleAddedCard";
import { appliableMermaid } from "./workflowMermaid";
import { insertTeamCommand } from "./teamCommandInsertion";
import { composerDraft, rememberComposerDraft } from "./composerDrafts";
import { useChatScroll } from "./useChatScroll";
import { AgentAvatar } from "./WorkspaceChrome";
import { DeputyModeMenu } from "./DeputyModeMenu";
import { ProjectPickerMenu, type ProjectChoice } from "./ProjectPickerMenu";
import { TeamAccessMenu } from "./TeamAccessMenu";
import type { ExecutionMode } from "./executionMode";
import { PendingRepliesBar, ReplyDelayMenu } from "./ReplyDelayControls";
import { MemberRequests } from "./MemberRequests";
import { InterruptedMembersBar, type InterruptedMember } from "./InterruptedMembersBar";
import { StopAllButton } from "./StopAllButton";
import { WorkingMembersBar, type WorkingMember } from "./WorkingMembersBar";
import type { DeputyDecisionPolicy, WorkspaceAgent, WorkspaceMessage } from "./types";
import { isGroupVisibleMessage, withoutTaskBlocks, workspaceMessageText } from "./groupChat";
import {
  activeMention,
  insertMentionAt,
  mentionCandidates,
  routeMention,
  routeUserMessage,
  userMentionsWork,
} from "./workspaceChat";
import { agentHarnessLabel } from "./agentModelLabels";
import {
  handoffsBeforeAnswer,
  cardMentionNumber,
  linkCardMentions,
  linkMemberMentions,
  memberMentionId,
  splitMemberMentions,
} from "./teamChatMentions";
import { CARD_STAGE_LABEL, type BoardCard } from "./taskCards";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

function formatTime(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

const PLACEHOLDER_ENVIRONMENT_ID = "00000000-0000-0000-0000-000000000000" as EnvironmentId;
const EMPTY_LINKED_ENVIRONMENTS = new Map<EnvironmentId, string>();

/**
 * The one conversation log for the Agents workspace: an individual agent's private chat and a
 * team's group chat both render here. It mounts a bounded window (`useChatScroll`) and fetches
 * earlier server pages on demand, so a long conversation neither renders nor downloads all of
 * its history at once.
 */
/**
 * The member the composer's Stop can end alone: whoever plain messages go to, or the manager.
 * Stopping it leaves the members it already handed work to running.
 */
function stopOnlyTarget(
  stoppable: ReadonlyArray<WorkingMember>,
  leaderId: string | null,
  onStop: ((requestId: string) => void) | undefined,
): { readonly name: string; readonly onConfirm: () => void } | undefined {
  if (onStop === undefined || stoppable.length < 2) return undefined;
  const target =
    stoppable.find((member) => member.agent.id === leaderId) ??
    stoppable.find((member) => member.isManager);
  if (target === undefined) return undefined;
  const requestIds = stoppable
    .filter((member) => member.agent.id === target.agent.id)
    .map((member) => member.requestId);
  return {
    name: target.agent.name,
    onConfirm: () => {
      for (const requestId of requestIds) onStop(requestId);
    },
  };
}

/** Grows the draft box with its text up to the four-line cap, then scrolls inside it. */
function fitComposerHeight(input: HTMLTextAreaElement): void {
  // A hidden box measures 0; keep its height until it is shown again.
  if (input.offsetParent === null) return;
  input.style.height = "auto";
  const contentHeight = input.scrollHeight;
  input.style.height = `${clampComposerHeight(contentHeight)}px`;
  input.style.overflowY = contentHeight > COMPOSER_MAX_HEIGHT_PX ? "auto" : "hidden";
}

export function TeamChat({
  members,
  cards,
  leader,
  messages,
  onSendMessage,
  onOpenTasks,
  onOpenAgent,
  onApplyMermaid,
  onTaggedAgentChange,
  readOnly = false,
  providers = [],
  environmentId,
  gitCwd,
  showSkillsInSlashMenu = true,
  deputyMode,
  replyDelay,
  projectChoices,
  selectedProjectKey,
  onSelectProject,
  onAddProject,
  projectLocked = false,
  working,
  waitingAgents,
  interrupted,
  queue,
  draftKey = "chat",
  hasOlder = false,
  onLoadOlder,
  composerControls,
  footerControls,
  teamAccess,
  rules,
}: {
  members: ReadonlyArray<WorkspaceAgent>;
  /** The team's board cards, so a `card #N` in a message shows where that card stands. */
  cards?: ReadonlyMap<number, BoardCard> | undefined;
  leader: WorkspaceAgent | null;
  messages: ReadonlyArray<WorkspaceMessage>;
  onSendMessage: (text: string, preferredAgentId?: string) => void;
  onOpenTasks: () => void;
  onOpenAgent: (agentId: string) => void;
  /** A team member replied with a ```mermaid workflow; apply it to the team's canvas. */
  onApplyMermaid?: ((code: string) => void) | undefined;
  /** Keeps the workspace inspector on the agent this draft is tagged for. */
  onTaggedAgentChange?: ((agentId: string | null) => void) | undefined;
  /** Older history exists on the server, before the first loaded message. */
  hasOlder?: boolean;
  /** Fetches the next older page when the reader reaches the start. */
  onLoadOlder?: (() => void | Promise<void>) | undefined;
  readOnly?: boolean;
  /** The environment's providers, so a tagged agent's own commands can be offered. */
  providers?: ReadonlyArray<ServerProvider>;
  environmentId?: EnvironmentId | undefined;
  gitCwd?: string | undefined;
  showSkillsInSlashMenu?: boolean;
  /** The deputy's mode, for a team the user leads; absent hides the switch. */
  deputyMode?:
    | {
        readonly value: DeputyDecisionPolicy;
        readonly onChange: (policy: DeputyDecisionPolicy) => void;
      }
    | undefined;
  /** How long the team waits to gather your messages, and when the waiting ones go out. */
  replyDelay?:
    | {
        readonly seconds: number;
        readonly onChange: (seconds: number) => void;
        /** When the waiting messages are sent (ms since epoch); null when none wait. */
        readonly deadline: number | null;
        readonly onSendNow: () => void;
        /** Takes back a message that is still waiting to be sent. */
        readonly onUnsend: (messageId: string) => void;
      }
    | undefined;
  /** The workspace's projects, when more than one can be opened from here. */
  projectChoices?: ReadonlyArray<ProjectChoice> | undefined;
  selectedProjectKey?: string | undefined;
  onSelectProject?: ((key: string) => void) | undefined;
  /** Adds a folder that is not a project yet, then moves the team there. */
  onAddProject?: (() => void) | undefined;
  /** The folder is shown but cannot change here (a lone agent's chat). */
  projectLocked?: boolean;
  /** A lone agent's own session while it waits on an approval or an answer. */
  waitingAgents?: ReadonlyArray<{ readonly threadId: string; readonly name: string }> | undefined;
  /** Members whose sessions are running now, each with Stop; absent hides the bar. */
  working?:
    | {
        readonly members: ReadonlyArray<WorkingMember>;
        readonly onStop: (requestId: string) => void;
        /** Stops every running session in the team, like a chat's Stop while it runs. */
        readonly onStopAll: () => void;
        /** Opens a member's live session to watch it think and work. */
        readonly onOpen?: ((agentId: string) => void) | undefined;
        /** Pauses or resumes a member: a paused member takes no queued work and no hand-offs. */
        readonly onTogglePaused?: ((agentId: string) => void) | undefined;
      }
    | undefined;
  /** Members whose runs were interrupted, each waiting for Continue; absent hides the bar. */
  interrupted?:
    | {
        readonly members: ReadonlyArray<InterruptedMember>;
        readonly onContinue: (requestIds: ReadonlyArray<string>) => void;
        readonly onDismiss: (requestId: string) => void;
      }
    | undefined;
  /** The team's rules, for the cards that announce one added from the chat. */
  rules?: ChatTeamRules | undefined;
  /** Keeps each conversation's unsent draft across tab switches and sessions. */
  draftKey?: string;
  /** Tasks still waiting in the team's queue, with a shortcut to the Tasks tab. */
  queue?:
    | {
        readonly count: number;
        readonly onOpen: () => void;
      }
    | undefined;
  /** Provider/model/effort controls for a single agent's chat, at the composer's bottom right. */
  composerControls?: ReactNode;
  /** The access mode menu, on the footer line beside the project picker. */
  footerControls?: ReactNode;
  /** The team's access level, set for every member at once; shown right of the project picker. */
  teamAccess?:
    | {
        readonly value: ExecutionMode | "mixed";
        readonly memberCount: number;
        readonly environmentId: string;
        readonly onChange: (mode: ExecutionMode) => void;
      }
    | undefined;
}) {
  const gt = useGT();
  const translate = useMessages();
  const [draft, setDraft] = useState(() => composerDraft(draftKey));
  /** The member the mention picker chose, so two members with the same name still route apart. */
  const [pickedMentionId, setPickedMentionId] = useState<string | null>(null);
  const stoppable = (working?.members ?? []).filter((member) => !member.stopping);
  // The "@…" typed at the caret; the member list follows it like a chat app's mention picker.
  const [typedMention, setTypedMention] = useState<{ start: number; query: string } | null>(null);
  const [highlight, setHighlight] = useState(0);
  const [caret, setCaret] = useState(0);
  const [commandHighlightId, setCommandHighlightId] = useState<string | null>(null);
  const [commandMenuDismissed, setCommandMenuDismissed] = useState(false);
  const [mentionConflict, setMentionConflict] = useState<string | null>(null);
  const [composerElement, setComposerElement] = useState<HTMLDivElement | null>(null);
  const commandListId = useId();
  const resolvedTheme = useRenderedAppearance();
  const inputRef = useRef<HTMLTextAreaElement>(null);

  // Grow the draft box with its content up to the four-line cap, then scroll inside it.
  const resizeComposer = () => {
    if (inputRef.current !== null) fitComposerHeight(inputRef.current);
  };

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- sizes the textarea DOM node to its text: a draft restored after a tab switch, and lines rewrapped when the width changes
  useEffect(() => {
    const input = inputRef.current;
    if (input === null) return;
    fitComposerHeight(input);
    let width = input.clientWidth;
    return observeResize(input, () => {
      if (input.clientWidth === width) return;
      width = input.clientWidth;
      fitComposerHeight(input);
    });
  }, []);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the draft lives in a store so an unmount keeps it
  useEffect(() => {
    rememberComposerDraft(draftKey, draft);
  }, [draft, draftKey]);

  const canMention = userMentionsWork(leader?.id ?? null);
  const mentionTarget = routeUserMessage(draft, members, leader?.id ?? null, pickedMentionId);
  const byId = new Map(members.map((member) => [member.id, member]));
  // Work stays in the agent session: the group only shows the request and its one final answer.
  // An agent's reply that only handed work out shows as its hand-off messages, not as a bubble.
  // A manager's answer shows after the hand-offs it made, so the chat ends with what it says.
  const shownMessages = messages.filter(
    (message) =>
      isGroupVisibleMessage(message) &&
      (message.role !== "agent" ||
        message.kind === "task" ||
        withoutTaskBlocks(workspaceMessageText(message.text)).length > 0),
  );
  const visibleMessages = handoffsBeforeAnswer(shownMessages);
  // What came right before each message as it was sent, for quoting replies.
  const sentAfter = new Map(
    shownMessages.map((message, index) => [message.id, shownMessages[index - 1]?.id]),
  );
  // A member's @name shows as a tag, which opens that member.
  const renderMention = (reference: ChatMarkdownContextReference) => {
    const cardNumber = cardMentionNumber(reference);
    const card = cardNumber === null ? undefined : cards?.get(cardNumber);
    if (cardNumber !== null) {
      if (card === undefined) return reference.label;
      // A card named in the chat shows where it stands on the board, which it opens.
      return (
        <Tooltip>
          <TooltipTrigger
            render={
              <button
                type="button"
                className="inline-flex items-center gap-1 rounded-full border border-border bg-muted/60 px-1.5 font-medium hover:bg-muted"
                onClick={onOpenTasks}
              />
            }
          >
            {`#${card.number}`}
            <span className="text-muted-foreground">{translate(CARD_STAGE_LABEL[card.stage])}</span>
          </TooltipTrigger>
          <TooltipPopup side="top">{card.title}</TooltipPopup>
        </Tooltip>
      );
    }
    const member = byId.get(memberMentionId(reference) ?? "");
    if (member === undefined) return reference.label;
    return (
      <button
        type="button"
        className="font-medium text-info-foreground hover:underline"
        onClick={() => onOpenAgent(member.id)}
      >
        {`@${member.name}`}
      </button>
    );
  };
  const { attach: attachChatLog, ...chatScroll } = useChatScroll({
    count: visibleMessages.length,
    lastIsOwn: visibleMessages[visibleMessages.length - 1]?.role === "user",
    hasOlder,
    onLoadOlder,
  });
  // Only messages the chat shows can be quoted: a hidden turn's prompt never surfaces in a reply.
  const messageById = new Map(visibleMessages.map((message) => [message.id, message]));
  // Without @, every message is for the lead, so its commands are the ones to offer.
  const taggedAgent = !canMention
    ? (leader ?? null)
    : mentionTarget.mention === null || mentionTarget.targetAgentId === null
      ? null
      : (byId.get(mentionTarget.targetAgentId) ?? null);

  const rawTrigger = detectComposerTrigger(draft, caret);
  const slashTrigger = rawTrigger?.kind === "slash-command" ? rawTrigger : null;
  const agentProvider =
    taggedAgent === null
      ? undefined
      : providers.find((provider) => provider.instanceId === taggedAgent.providerInstanceId);
  const providerAvailable =
    agentProvider !== undefined &&
    agentProvider.enabled &&
    agentProvider.installed &&
    agentProvider.status !== "disabled" &&
    agentProvider.status !== "error";
  const resolvedSkills =
    providerAvailable && agentProvider !== undefined
      ? resolveProviderSkillsForCwd(agentProvider, gitCwd)
      : [];
  const scopedSkills =
    taggedAgent !== null && taggedAgent.skills.length > 0
      ? resolvedSkills.filter(
          (skill) =>
            taggedAgent.skills.includes(skill.name) ||
            (skill.displayName !== undefined && taggedAgent.skills.includes(skill.displayName)),
        )
      : resolvedSkills;
  const { refresh: refreshWorkspaceSnapshot, scanning: workspaceSkillsScanning } =
    useProviderWorkspaceSnapshotRefresh({
      environmentId: environmentId ?? null,
      gitCwd: gitCwd ?? null,
      instanceId: agentProvider?.instanceId,
    });
  const composerTrigger: ComposerTrigger | null =
    slashTrigger !== null &&
    taggedAgent !== null &&
    providerAvailable &&
    environmentId !== undefined &&
    !readOnly
      ? slashTrigger
      : null;
  const {
    items: commandItems,
    isLoading: commandLoading,
    emptyState: commandEmptyState,
  } = useComposerMenuItems({
    composerTrigger,
    environmentId: environmentId ?? PLACEHOLDER_ENVIRONMENT_ID,
    linkedEnvironments: EMPTY_LINKED_ENVIRONMENTS,
    gitCwd: gitCwd ?? null,
    activeThreadId: null,
    pullRequestProjectId: null,
    pullRequestRepository: null,
    threadPullRequests: undefined,
    sideChatAvailable: false,
    sideChatDisabledReason: null,
    freshSessionAvailable: true,
    compactSlashCommand: taggedAgent === null ? null : { enabled: true, reason: null },
    selectedProvider: agentProvider?.driver ?? ("codex" as ProviderDriverKind),
    selectedProviderSkills: scopedSkills,
    selectedProviderSlashCommands:
      providerAvailable && agentProvider !== undefined
        ? resolveProviderSlashCommandsForCwd(agentProvider, gitCwd)
        : [],
    showSkillsInSlashMenu,
    workspaceSkillsScanning,
    questionAttachmentTarget: null,
    modelMentions: { instanceEntries: [], modelOptionsByInstance: new Map() },
    allowBuiltInSlashCommandsAfterText: true,
  });

  const send = () => {
    if (readOnly) return;
    const text = draft.trim();
    if (text.length === 0) return;
    onSendMessage(text, pickedMentionId ?? undefined);
    setDraft("");
    setCaret(0);
    setTypedMention(null);
    setMentionConflict(null);
    setPickedMentionId(null);
    setCommandHighlightId(null);
    // Re-measure after the cleared draft renders so the box snaps back to one line.
    requestAnimationFrame(resizeComposer);
  };

  const candidates =
    typedMention !== null ? mentionCandidates(members, typedMention.query) : members;
  const pickerOpen = typedMention !== null && candidates.length > 0;
  const commandMenuVisible = composerTrigger !== null && !commandMenuDismissed;
  const commandHintVisible =
    slashTrigger !== null && taggedAgent === null && !readOnly && !commandMenuDismissed;
  const commandUnavailableVisible =
    slashTrigger !== null &&
    taggedAgent !== null &&
    (!providerAvailable || environmentId === undefined) &&
    !readOnly &&
    !commandMenuDismissed;
  const commandPanelOpen = commandMenuVisible || commandHintVisible || commandUnavailableVisible;
  const activeCommandItemId =
    commandItems.find((item) => item.id === commandHighlightId)?.id ?? commandItems[0]?.id ?? null;
  const activeCommandItem = commandItems.find((item) => item.id === activeCommandItemId) ?? null;

  const syncMention = (text: string, nextCaret: number) => {
    setCaret(nextCaret);
    if (!canMention) return;
    const next = activeMention(text, nextCaret);
    setTypedMention(next);
    if (next !== null) setHighlight(0);
    setMentionConflict(null);
    const nextRoute = routeMention(text, members, null, pickedMentionId);
    if (nextRoute.mention === null) {
      setPickedMentionId(null);
      if (mentionTarget.mention !== null) onTaggedAgentChange?.(null);
    } else if (nextRoute.targetAgentId !== mentionTarget.targetAgentId) {
      onTaggedAgentChange?.(nextRoute.targetAgentId);
    }
    // Editing away from the picked duplicate forgets the pick.
    if (nextRoute.targetAgentId !== pickedMentionId) setPickedMentionId(null);
  };

  const insertMention = (member: WorkspaceAgent) => {
    const active = routeMention(draft, members, null, pickedMentionId);
    if (active.mention !== null) {
      setMentionConflict(
        active.targetAgentId === member.id
          ? gt("@{name} is already tagged.", { name: member.name })
          : gt("One agent per message. Remove @{name} first.", { name: active.mention }),
      );
      return;
    }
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
    setCaret(result.caret);
    setTypedMention(null);
    setMentionConflict(null);
    setPickedMentionId(member.id);
    onTaggedAgentChange?.(member.id);
    requestAnimationFrame(() => {
      const input = inputRef.current;
      if (input === null) return;
      input.focus();
      input.setSelectionRange(result.caret, result.caret);
      resizeComposer();
    });
  };

  const insertCommandItem = (item: ComposerCommandItem) => {
    if (
      composerTrigger === null ||
      (item.type !== "slash-command" &&
        item.type !== "provider-slash-command" &&
        item.type !== "skill")
    ) {
      return;
    }
    const { text: next, caret: nextCaret } = insertTeamCommand(draft, composerTrigger, item);
    setDraft(next);
    setCaret(nextCaret);
    setCommandHighlightId(null);
    setCommandMenuDismissed(false);
    setTypedMention(null);
    setMentionConflict(null);
    requestAnimationFrame(() => {
      const input = inputRef.current;
      if (input === null) return;
      input.focus();
      input.setSelectionRange(nextCaret, nextCaret);
      resizeComposer();
    });
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div
          ref={attachChatLog}
          className="scrollbar-gutter-both min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3"
        >
          {messages.length === 0 ? (
            <div className="grid h-full place-items-center text-center">
              <div>
                <ListChecksIcon className="mx-auto size-7 text-muted-foreground" />
                <p className="mt-2 text-xs font-medium">
                  <T>No messages yet</T>
                </p>
                <p className="mt-1 max-w-64 text-3xs leading-relaxed text-muted-foreground">
                  {canMention ? (
                    <T>
                      Message the team to assign work. Mention an agent with @ to route it directly.
                    </T>
                  ) : (
                    <T>Message the team to assign work. The manager hands it to its members.</T>
                  )}
                </p>
              </div>
            </div>
          ) : (
            <>
              {chatScroll.start === 0 ? (
                hasOlder ? (
                  <div className="flex justify-center">
                    <Button size="xs" variant="ghost" onClick={chatScroll.loadOlder}>
                      <T>Load earlier messages</T>
                    </Button>
                  </div>
                ) : null
              ) : (
                <div className="flex justify-center">
                  <Button size="xs" variant="ghost" onClick={chatScroll.showEarlier}>
                    {gt(
                      "{count, plural, one {Show {count} earlier message} other {Show earlier messages ({count})}}",
                      { count: chatScroll.start },
                    )}
                  </Button>
                </div>
              )}
              {visibleMessages.slice(chatScroll.start).map((message) => {
                const sender = message.senderId ? (byId.get(message.senderId) ?? null) : null;
                const recipient = message.recipientId
                  ? (byId.get(message.recipientId) ?? null)
                  : null;
                // Like a messenger, a reply quotes its message only when others came in between.
                const repliedTo =
                  message.replyToId === undefined || sentAfter.get(message.id) === message.replyToId
                    ? undefined
                    : messageById.get(message.replyToId);
                if (message.ruleId !== undefined) {
                  return (
                    <RuleAddedCard
                      key={message.id}
                      text={workspaceMessageText(message.text)}
                      ruleId={message.ruleId}
                      was={message.ruleWas}
                      rules={rules}
                    />
                  );
                }
                if (message.role === "system") {
                  return (
                    <p key={message.id} className="text-center text-4xs text-muted-foreground">
                      {workspaceMessageText(message.text)}
                    </p>
                  );
                }
                if (message.role === "user") {
                  return (
                    <div key={message.id} className="flex justify-end">
                      <div className="max-w-[78%]">
                        <div className="whitespace-pre-wrap rounded-2xl rounded-br-sm bg-primary px-3 py-2 text-xs text-primary-foreground">
                          {message.kind === "task" ? (
                            <button
                              type="button"
                              className="flex w-full items-start gap-2 text-left"
                              onClick={onOpenTasks}
                            >
                              <ListChecksIcon className="mt-0.5 size-3.5 shrink-0" />
                              <span className="min-w-0 flex-1">
                                {workspaceMessageText(message.text)}
                              </span>
                              <ChevronRightIcon className="mt-0.5 size-3 shrink-0 opacity-70" />
                            </button>
                          ) : (
                            splitMemberMentions(workspaceMessageText(message.text), members).map(
                              (part, partIndex) =>
                                part.memberId === undefined ? (
                                  part.text
                                ) : (
                                  <span
                                    // Parts of one message never reorder.
                                    // oxlint-disable-next-line react/no-array-index-key
                                    key={partIndex}
                                    className="rounded bg-primary-foreground/20 px-1 font-semibold"
                                  >
                                    {part.text}
                                  </span>
                                ),
                            )
                          )}
                        </div>
                        <p className="mt-0.5 flex items-center justify-end gap-1.5 text-end text-4xs text-muted-foreground">
                          {message.pending === true && replyDelay !== undefined && !readOnly ? (
                            // Nothing has reached an agent yet, so it can still be taken back.
                            <button
                              type="button"
                              className="flex items-center gap-0.5 font-medium hover:text-foreground"
                              onClick={() => replyDelay.onUnsend(message.id)}
                            >
                              <Undo2Icon className="size-3" />
                              <T>Unsend</T>
                            </button>
                          ) : null}
                          {message.pending === true
                            ? gt("Waiting to send · {time}", { time: formatTime(message.at) })
                            : recipient !== null
                              ? gt("to @{name} · {time}", {
                                  name: recipient.name,
                                  time: formatTime(message.at),
                                })
                              : formatTime(message.at)}
                        </p>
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
                        <span className="block text-4xs font-medium text-muted-foreground">
                          <T>Task assigned</T>
                        </span>
                        <span className="mt-0.5 block text-xs">
                          {workspaceMessageText(message.text)}
                        </span>
                      </span>
                      <ChevronRightIcon className="mt-1 size-3.5 shrink-0 text-muted-foreground" />
                    </button>
                  );
                }
                return (
                  <div key={message.id} className="flex w-full max-w-[92%] items-start gap-2">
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
                    <div className="min-w-0 flex-1">
                      <span className="block truncate text-3xs font-semibold">
                        {sender?.name ?? gt("Agent")}
                        {recipient === null ? null : (
                          // Who it is talking to, like a reply in a group chat.
                          <span className="font-normal text-info-foreground">
                            {" "}
                            {gt("→ @{name}", { name: recipient.name })}
                          </span>
                        )}
                      </span>
                      {repliedTo === undefined ? null : (
                        <div className="mt-1 line-clamp-2 rounded-lg border-s-2 border-primary/40 bg-background/70 px-2 py-1 text-4xs text-muted-foreground">
                          {workspaceMessageText(repliedTo.text)}
                        </div>
                      )}
                      <div className="mt-0.5 min-w-0 rounded-2xl rounded-tl-sm border border-border bg-card px-3 py-2 text-xs">
                        {/* Answers come from real sessions in markdown; render them like the chat page. */}
                        <ChatMarkdown
                          text={linkCardMentions(
                            linkMemberMentions(
                              withoutTaskBlocks(workspaceMessageText(message.text)),
                              members,
                            ),
                            new Set(cards?.keys() ?? []),
                          )}
                          renderContextReference={renderMention}
                          cwd={gitCwd}
                          environmentId={environmentId}
                          isStreaming={false}
                          headingLevelOffset={2}
                        />
                      </div>
                      {/* The time sits under the bubble, like a messenger. */}
                      <p className="mt-0.5 ps-1 text-4xs text-muted-foreground">
                        {formatTime(message.at)}
                      </p>
                      {message.workflowApplied === true ? (
                        // The deputy's mode let it apply this workflow when the answer arrived.
                        <p className="mt-1 flex items-center gap-1 text-4xs text-success-foreground">
                          <CheckIcon className="size-3" />
                          <T>Applied to the team workflow</T>
                        </p>
                      ) : onApplyMermaid !== undefined &&
                        appliableMermaid(message.text) !== null ? (
                        <Button
                          size="xs"
                          variant="outline"
                          className="mt-1"
                          onClick={() => onApplyMermaid(appliableMermaid(message.text)!)}
                        >
                          <WorkflowIcon className="size-3.5" />
                          <T>Apply workflow</T>
                        </Button>
                      ) : null}
                    </div>
                  </div>
                );
              })}
            </>
          )}
        </div>
        {/* Messenger-style jumps: to the first message, and back to the latest with a count of new ones. */}
        <div className="pointer-events-none absolute end-4 bottom-3 flex flex-col items-end gap-1.5">
          {chatScroll.edges.atTop ? null : (
            <Button
              size="icon-sm"
              variant="glass"
              className="pointer-events-auto"
              aria-label={gt("Scroll to the first message")}
              onClick={() => chatScroll.scrollTo("top")}
            >
              <ArrowUpIcon className="size-4" />
            </Button>
          )}
          {chatScroll.edges.atBottom ? null : (
            <Button
              size={chatScroll.unseen > 0 ? "sm" : "icon-sm"}
              variant={chatScroll.unseen > 0 ? "default" : "glass"}
              className="pointer-events-auto"
              aria-label={
                chatScroll.unseen > 0
                  ? gt("{count, plural, one {{count} new message} other {{count} new messages}}", {
                      count: chatScroll.unseen,
                    })
                  : gt("Scroll to the latest message")
              }
              onClick={() => chatScroll.scrollTo("bottom")}
            >
              <ArrowDownIcon className="size-4" />
              {chatScroll.unseen > 0 ? <span className="text-xs">{chatScroll.unseen}</span> : null}
            </Button>
          )}
        </div>
      </div>

      <div ref={setComposerElement} className="relative shrink-0 border-t border-border p-2.5">
        {/* A member whose harness asks something waits until it is answered here. */}
        {working === undefined || environmentId === undefined
          ? null
          : working.members.map(({ requestId, agent }) =>
              agent.threadId === undefined ? null : (
                <MemberRequests
                  key={requestId}
                  className="mb-2"
                  environmentId={environmentId}
                  threadId={agent.threadId}
                  agentName={agent.name}
                />
              ),
            )}
        {environmentId === undefined
          ? null
          : waitingAgents?.map((waiting) => (
              <MemberRequests
                key={waiting.threadId}
                className="mb-2"
                environmentId={environmentId}
                threadId={waiting.threadId}
                agentName={waiting.name}
              />
            ))}
        {queue === undefined || queue.count === 0 ? null : (
          <button
            type="button"
            onClick={queue.onOpen}
            className="mb-2 flex w-full items-center gap-2 rounded-lg border border-border bg-muted/40 px-2.5 py-1 text-3xs text-muted-foreground hover:bg-accent/60 hover:text-foreground"
          >
            <ListChecksIcon className="size-3" />
            {gt("{count} waiting in the queue", { count: queue.count })}
            <span className="ml-auto font-medium">
              <T>Open</T>
            </span>
          </button>
        )}
        {interrupted === undefined || readOnly ? null : (
          <InterruptedMembersBar
            members={interrupted.members}
            onContinue={interrupted.onContinue}
            onDismiss={interrupted.onDismiss}
          />
        )}
        {working === undefined ? null : (
          <WorkingMembersBar
            working={working.members}
            environmentId={environmentId}
            onStop={working.onStop}
            onStopAll={working.onStopAll}
            onOpen={working.onOpen}
            onTogglePaused={working.onTogglePaused}
          />
        )}
        {replyDelay === undefined || replyDelay.deadline === null ? null : (
          <PendingRepliesBar deadline={replyDelay.deadline} onSendNow={replyDelay.onSendNow} />
        )}
        <DeferredComposerCommandMenuLayer open={commandPanelOpen} anchor={composerElement}>
          {commandHintVisible ? (
            <div className="rounded-xl border border-border bg-popover px-3 py-2.5 text-xs text-muted-foreground shadow-md">
              <T>Type @ and pick one agent to browse their commands and skills.</T>
            </div>
          ) : commandUnavailableVisible ? (
            <div className="rounded-xl border border-border bg-popover px-3 py-2.5 text-xs text-muted-foreground shadow-md">
              <T>Commands are unavailable for this agent.</T>
            </div>
          ) : (
            <ComposerCommandMenu
              listId={commandListId}
              items={commandItems}
              resolvedTheme={resolvedTheme}
              isLoading={commandLoading}
              triggerKind={composerTrigger?.kind ?? null}
              emptyStateText={commandEmptyState}
              activeItemId={activeCommandItemId}
              onHighlightedItemChange={setCommandHighlightId}
              onSelect={insertCommandItem}
            />
          )}
        </DeferredComposerCommandMenuLayer>
        {pickerOpen ? (
          <div
            role="listbox"
            className="absolute bottom-full left-2.5 z-10 mb-1 max-h-64 w-72 overflow-y-auto rounded-lg border border-border bg-popover p-1 shadow-md"
          >
            <p className="px-2 py-1 text-4xs text-muted-foreground">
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
                    {[agentHarnessLabel(member), member.model].filter(Boolean).join(" · ")}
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
        {mentionConflict === null ? null : (
          <p className="mb-1 text-3xs text-destructive">{mentionConflict}</p>
        )}
        <div className="flex items-end gap-1 rounded-xl border border-border bg-background p-1.5 focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring/40">
          <textarea
            ref={inputRef}
            rows={1}
            value={draft}
            disabled={readOnly}
            aria-autocomplete={commandMenuVisible ? "list" : undefined}
            aria-controls={commandMenuVisible ? commandListId : undefined}
            aria-expanded={commandMenuVisible}
            aria-activedescendant={
              commandMenuVisible && activeCommandItemId !== null
                ? composerSuggestionOptionId(commandListId, activeCommandItemId)
                : undefined
            }
            aria-label={canMention ? gt("Message team or @ one agent") : gt("Message the team")}
            placeholder={
              readOnly
                ? gt("Read-only")
                : canMention
                  ? gt("Message team or @ one agent")
                  : gt("Message the team")
            }
            className="max-h-28 min-h-8 min-w-0 flex-1 resize-none bg-transparent px-1 py-1.5 text-xs outline-none placeholder:text-muted-foreground"
            onChange={(event) => {
              const value = event.target.value;
              setDraft(value);
              setCommandMenuDismissed(false);
              syncMention(value, event.target.selectionStart);
              resizeComposer();
              if (
                detectComposerTrigger(value, event.target.selectionStart)?.kind === "slash-command"
              ) {
                refreshWorkspaceSnapshot();
              }
            }}
            onSelect={(event) =>
              syncMention(event.currentTarget.value, event.currentTarget.selectionStart)
            }
            onBlur={() => {
              setTypedMention(null);
              setCommandMenuDismissed(true);
            }}
            onKeyDown={(event) => {
              // Enter commits an IME word (Vietnamese/CJK); it must not send or pick a mention.
              if (
                (event.key === "Enter" || event.key === "Tab") &&
                (event.nativeEvent.isComposing || event.keyCode === 229)
              ) {
                return;
              }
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
              if (commandMenuVisible) {
                if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                  event.preventDefault();
                  if (commandItems.length > 0) {
                    const current = commandItems.findIndex(
                      (item) => item.id === activeCommandItemId,
                    );
                    const step = event.key === "ArrowDown" ? 1 : -1;
                    const nextIndex =
                      (Math.max(current, 0) + step + commandItems.length) % commandItems.length;
                    setCommandHighlightId(commandItems[nextIndex]?.id ?? null);
                  }
                  return;
                }
                if (event.key === "Enter" || event.key === "Tab") {
                  event.preventDefault();
                  if (activeCommandItem !== null) insertCommandItem(activeCommandItem);
                  return;
                }
                if (event.key === "Escape") {
                  event.preventDefault();
                  setCommandMenuDismissed(true);
                  return;
                }
              }
              if ((commandHintVisible || commandUnavailableVisible) && event.key === "Escape") {
                event.preventDefault();
                setCommandMenuDismissed(true);
                return;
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
            onClick={() => {
              setDraft((current) => `${current}🙂`);
              requestAnimationFrame(resizeComposer);
            }}
          >
            <SmileIcon className="size-4" />
          </Button>
          {composerControls}
          {/* While the team works and nothing is typed, Send becomes Stop, like a chat. */}
          {stoppable.length > 0 && draft.trim().length === 0 ? (
            <StopAllButton
              count={stoppable.length}
              disabled={readOnly || working === undefined}
              onConfirm={() => working?.onStopAll()}
              only={stopOnlyTarget(stoppable, leader?.id ?? null, working?.onStop)}
            />
          ) : (
            <Button
              aria-label={gt("Send message")}
              size="icon-sm"
              variant="default"
              disabled={readOnly || draft.trim().length === 0}
              onClick={send}
            >
              <SendIcon className="size-4" />
            </Button>
          )}
        </div>
        <div className="mt-0.5 flex items-center gap-2">
          {replyDelay === undefined ? null : (
            <ReplyDelayMenu
              value={replyDelay.seconds}
              onChange={replyDelay.onChange}
              disabled={readOnly}
            />
          )}
          {deputyMode === undefined ? null : (
            <DeputyModeMenu
              value={deputyMode.value}
              onChange={deputyMode.onChange}
              disabled={readOnly}
            />
          )}
          <ProjectPickerMenu
            choices={projectChoices}
            selectedKey={selectedProjectKey}
            onSelect={onSelectProject}
            onAddProject={onAddProject}
            disabled={readOnly || projectLocked}
          />
          {teamAccess === undefined ? null : (
            <TeamAccessMenu
              value={teamAccess.value}
              memberCount={teamAccess.memberCount}
              environmentId={teamAccess.environmentId}
              onChange={teamAccess.onChange}
              disabled={readOnly}
            />
          )}
          {footerControls}
          <p className="min-w-0 truncate px-1 text-4xs text-muted-foreground">
            {mentionTarget.mention
              ? gt("Routing to @{name}", { name: mentionTarget.mention })
              : leader
                ? gt("Plain messages go to {name}", { name: leader.name })
                : null}
          </p>
        </div>
      </div>
    </div>
  );
}
