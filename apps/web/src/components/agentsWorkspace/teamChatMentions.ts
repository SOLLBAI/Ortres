import {
  formatComposerContextHref,
  parseComposerContextHref,
} from "@ortres/shared/composerContextReferences";

import type { WorkspaceAgent, WorkspaceMessage } from "./types";

/** The context kind a member's @mention is linked as, so the chat renders it as a tag. */
const MEMBER_MENTION_KIND = "team-member";

type Member = Pick<WorkspaceAgent, "id" | "name">;

/**
 * The message without the @mention that routed it, when it starts with one: the member reads
 * what the user asked, not its own name, and the chat already says who it went to.
 */
export function withoutLeadingMention(text: string, name: string): string {
  const trimmed = text.trimStart();
  const token = `@${name.trim()}`;
  if (token.length < 2 || !trimmed.toLowerCase().startsWith(token.toLowerCase())) return text;
  const after = trimmed[token.length] ?? "";
  if (/[\p{L}\p{N}_-]/u.test(after)) return text;
  const rest = trimmed.slice(token.length).replace(/^[\s,:;]+/u, "");
  return rest.length === 0 ? text : rest;
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** One pattern for every member's @name, the longest first, so "@Kilo Code 10" is not "@Kilo Code 1". */
function mentionPattern(members: ReadonlyArray<Member>): RegExp | null {
  const names = members
    .map((member) => member.name.trim())
    .filter((name) => name.length > 0 && !/[[\]]/.test(name))
    .sort((a, b) => b.length - a.length)
    .map(escapeRegExp);
  if (names.length === 0) return null;
  return new RegExp(`(^|[^\\p{L}\\p{N}_@])@(${names.join("|")})(?![\\p{L}\\p{N}_-])`, "giu");
}

function memberByName(members: ReadonlyArray<Member>, name: string): Member | undefined {
  const lower = name.toLowerCase();
  return members.find((member) => member.name.trim().toLowerCase() === lower);
}

/**
 * Markdown with each member's @mention outside code turned into a link the chat renders as a
 * tag (see memberMentionId).
 */
export function linkMemberMentions(text: string, members: ReadonlyArray<Member>): string {
  const pattern = mentionPattern(members);
  if (pattern === null || !text.includes("@")) return text;
  return text
    .split(/(```[\s\S]*?```|`[^`\n]*`)/u)
    .map((part, index) =>
      index % 2 === 1
        ? part
        : part.replace(pattern, (whole, before: string, name: string) => {
            const member = memberByName(members, name);
            if (member === undefined) return whole;
            const href = formatComposerContextHref(MEMBER_MENTION_KIND, member.id as never);
            if (parseComposerContextHref(href) === null) return whole;
            return `${before}[@${member.name}](${href})`;
          }),
    )
    .join("");
}

/** The context kind a board card's `card #N` is linked as, so the chat shows it as a chip. */
const CARD_MENTION_KIND = "team-card";

/**
 * Links each `card #N` naming a card on the team's board, outside code, so the chat shows the
 * card and where it stands; a number with no card stays plain text.
 */
export function linkCardMentions(text: string, cards: ReadonlySet<number>): string {
  if (cards.size === 0 || !/card\s*#\d/i.test(text)) return text;
  return text
    .split(/(```[\s\S]*?```|`[^`\n]*`)/u)
    .map((part, index) =>
      index % 2 === 1
        ? part
        : part.replace(
            /(^|[^\w[])(card\s*#(\d{1,6}))\b/giu,
            (whole, before: string, label: string, n: string) =>
              cards.has(Number(n))
                ? `${before}[${label}](${formatComposerContextHref(CARD_MENTION_KIND, n as never)})`
                : whole,
          ),
    )
    .join("");
}

/** The card a linked `card #N` points at, from its context reference. */
export function cardMentionNumber(reference: {
  readonly kind: string;
  readonly contextId: string;
}): number | null {
  return reference.kind === CARD_MENTION_KIND ? Number(reference.contextId) : null;
}

/** The member a linked @mention points at, from its context reference. */
export function memberMentionId(reference: {
  readonly kind: string;
  readonly contextId: string;
}): string | null {
  return reference.kind === MEMBER_MENTION_KIND ? reference.contextId : null;
}

/**
 * The members @mentioned in a reply, in order and once each. Mentions in code (a ```tasks block,
 * `inline code`) are not counted: those are hand-off lines or quoted text, not someone being told.
 */
export function mentionedMemberIds(
  text: string,
  members: ReadonlyArray<Member>,
): ReadonlyArray<string> {
  const ids: string[] = [];
  text.split(/(```[\s\S]*?```|`[^`\n]*`)/u).forEach((part, index) => {
    if (index % 2 === 1) return;
    for (const piece of splitMemberMentions(part, members)) {
      if (piece.memberId !== undefined && !ids.includes(piece.memberId)) ids.push(piece.memberId);
    }
  });
  return ids;
}

/** Plain text split into its parts, each @mention of a member as its own part. */
export function splitMemberMentions(
  text: string,
  members: ReadonlyArray<Member>,
): ReadonlyArray<{ readonly text: string; readonly memberId?: string }> {
  const pattern = mentionPattern(members);
  if (pattern === null || !text.includes("@")) return [{ text }];
  const parts: Array<{ text: string; memberId?: string }> = [];
  let last = 0;
  for (const match of text.matchAll(pattern)) {
    const before = match[1] ?? "";
    const name = match[2] ?? "";
    const member = memberByName(members, name);
    if (member === undefined) continue;
    const start = (match.index ?? 0) + before.length;
    if (start > last) parts.push({ text: text.slice(last, start) });
    parts.push({ text: `@${name}`, memberId: member.id });
    last = start + name.length + 1;
  }
  if (last < text.length) parts.push({ text: text.slice(last) });
  return parts;
}

function isHandoffFrom(message: WorkspaceMessage, senderId: string): boolean {
  return (
    message.role === "agent" &&
    message.final !== true &&
    message.senderId === senderId &&
    message.recipientId != null
  );
}

/**
 * The chat's messages with a manager's answer after the hand-offs it made in that answer, so
 * the last thing in the chat is what it says, not who got which task.
 */
export function handoffsBeforeAnswer(
  messages: ReadonlyArray<WorkspaceMessage>,
): ReadonlyArray<WorkspaceMessage> {
  const ordered = [...messages];
  for (let index = 0; index < ordered.length; index += 1) {
    const answer = ordered[index];
    if (answer?.role !== "agent" || answer.final !== true || answer.senderId == null) continue;
    // Only up to its last hand-off: notes posted after that (another member stopping, a take-over)
    // came later and stay after the answer.
    let end = index;
    for (let next = index + 1; next < ordered.length; next += 1) {
      const candidate = ordered[next]!;
      if (isHandoffFrom(candidate, answer.senderId)) end = next;
      else if (candidate.role !== "system") break;
    }
    if (end === index) continue;
    ordered.splice(index, 1);
    ordered.splice(end, 0, answer);
    index = end;
  }
  return ordered;
}
