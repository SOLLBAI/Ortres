/**
 * The board card a task names to take part in (`card #5`), or null when it names none. Written
 * apart from issue numbers (`#565`), which say nothing about who does the work.
 */
export function cardReference(text: string): number | null {
  const found = /(?:^|[^\w])card\s*#(\d{1,6})\b/i.exec(text)?.[1];
  return found === undefined ? null : Number(found);
}

/** The card a queue key names (`card #12`, `#12`), or null for a key the manager made up. */
export function cardOfKey(key: string): number | null {
  const found = /^\s*(?:card\s*)?#(\d{1,6})\s*$/i.exec(key)?.[1];
  return found === undefined ? null : Number(found);
}

/** How the app opens the turns that tell an agent of replies, of cards in To do or of a stopped run. */
const WAKE_HEADING =
  /^\[(?:New replies to you|Everyone you asked has replied|Nobody in the team is working|@.+ (?:stopped before finishing|(?:answered your message|mentioned you) in the team chat))/u;

interface CardTask {
  readonly title: string;
  readonly assignedBy?: string | undefined;
  readonly takeover?: boolean | undefined;
}

/** Whether a turn only tells its agent something (a wake, a take-over), so it is work on no card. */
const onlyInforms = (task: CardTask): boolean =>
  task.assignedBy === undefined && (task.takeover === true || WAKE_HEADING.test(task.title));

/**
 * The tasks on a card that decide where it stands, what it is called and who holds it. Turns that
 * only inform their agent carry its number too, and decide only when it has no other task.
 */
export function cardWork<T extends CardTask>(onCard: ReadonlyArray<T>): ReadonlyArray<T> {
  const work = onCard.filter((task) => !onlyInforms(task));
  return work.length > 0 ? work : onCard;
}

/**
 * The tasks that say who has a card, for taking it back or off the board. The user naming a card to
 * the manager puts its number on the manager's own turn, which has it only when nothing else does.
 */
export function cardHolders<T extends CardTask & { readonly agentId: string }>(
  onCard: ReadonlyArray<T>,
  managerId: string | null | undefined,
): ReadonlyArray<T> {
  const work = cardWork(onCard);
  const others = work.filter((task) => task.assignedBy !== undefined || task.agentId !== managerId);
  return others.length > 0 ? others : work;
}

/** The card a task is on: its number on the board, or the card its text names. */
function taskCardNumber(task: { readonly title: string; readonly card?: number }): number | null {
  return task.card ?? cardReference(task.title);
}

/**
 * Whether new work is on the card an existing task is on, so a second member is not handed a card
 * one already holds. Only an explicit `card #N` counts: tasks that look alike (five members each
 * building a UI, two fixes naming the same issue) are separate cards and never refused.
 */
export function sameCardWork(
  existing: { readonly title: string; readonly card?: number },
  work: string,
): boolean {
  const card = cardReference(work);
  return card !== null && card === taskCardNumber(existing);
}

/** Whether two pieces of new work name the same card. */
export function sameTeamWork(left: string, right: string): boolean {
  const card = cardReference(left);
  return card !== null && card === cardReference(right);
}

/** The first issue number a task names (`#565`), or null when it names none. */
export function primaryIssueReference(task: string): string | null {
  return /(?:^|[^\w&])#(\d{1,7})\b/.exec(task)?.[1] ?? null;
}

/**
 * Whether a member is busy for a hand-off: a request still running, or a task of its own queued or
 * running. The server's refusal and the browser's dispatch both use this, so the tool never
 * reports "sent" for a member the browser then refuses.
 */
export function memberHasWorkOut(
  doc: {
    readonly groupRequests?: ReadonlyArray<{
      readonly agentId?: unknown;
      readonly status?: unknown;
    }>;
    readonly tasks: ReadonlyArray<{ readonly agentId: string; readonly status: string }>;
  },
  agentId: string,
): boolean {
  return (
    (doc.groupRequests ?? []).some(
      (request) => request.status === "running" && request.agentId === agentId,
    ) ||
    doc.tasks.some(
      (task) => task.agentId === agentId && (task.status === "queued" || task.status === "running"),
    )
  );
}

/** The provider instance and model a member runs on, as one comparable key. */
export function teamMemberModelKey(member: {
  readonly providerInstanceId: string;
  readonly model: string;
}): string {
  return `${member.providerInstanceId}\u0000${member.model}`;
}

/**
 * Whether the queue skips a member whose latest team request failed on the model it still runs:
 * a rejected model or spent quota fails every task in seconds. The hold lifts when the model or
 * provider changes; a direct hand-off still reaches the member, as its new latest request.
 */
export function memberHeldAfterFailure(
  doc: {
    readonly groupRequests?: ReadonlyArray<{
      readonly agentId?: unknown;
      readonly status?: unknown;
      readonly createdAt?: unknown;
      readonly failedOn?: unknown;
    }>;
  },
  member: { readonly id: string; readonly providerInstanceId: string; readonly model: string },
): boolean {
  let latest: { readonly status?: unknown; readonly failedOn?: unknown } | undefined;
  let latestAt = "";
  for (const request of doc.groupRequests ?? []) {
    if (request.agentId !== member.id) continue;
    const at = typeof request.createdAt === "string" ? request.createdAt : "";
    if (latest === undefined || at >= latestAt) {
      latest = request;
      latestAt = at;
    }
  }
  return (
    latest?.status === "failed" &&
    typeof latest.failedOn === "string" &&
    latest.failedOn === teamMemberModelKey(member)
  );
}

function normalizeTeamWork(task: string): string {
  return task.trim().replace(/\s+/g, " ").toLowerCase();
}

/**
 * Whether a task only tells a member to stop work they already have, so queuing it would hand out
 * a stop instruction as work. Stopping a run is `team_cancel`'s job. Conservative: the whole task
 * must be a cancel/stop instruction, so "cancel the old job and start the new one" still queues.
 */
export function isCancelOnlyTask(task: string): boolean {
  const text = normalizeTeamWork(task)
    .replace(/[.!?…]+$/u, "")
    .trim();
  if (text === "") return false;
  // New work asked after the cancel ("cancel the old job and start the new one") is not cancel-only.
  if (/\b(and|then|rồi|sau đó)\s+(start|begin|run|do|write|fix|make)\b/.test(text)) return false;
  // A cancel verb opening the task, optionally naming the work, with nothing else asked.
  if (/^(hủy|huỷ|huy)\b/u.test(text)) return true;
  if (/^(cancel|stop|abort|halt)\b/.test(text)) return true;
  if (/^(bỏ qua|bo qua)\b/u.test(text)) return true;
  if (/^(đừng|dung)\s+(làm|lam|chạy|chay|tiếp tục|tiep tuc)\b/u.test(text)) return true;
  if (/^(do not|don't|never)\s+(run|start|continue|work on|do)\b/.test(text)) return true;
  if (/^(please\s+)?(ignore|skip|drop)\s+/.test(text) && /\b(task|issue|work|job)\b/.test(text)) {
    return true;
  }
  // "… bỏ qua task này" / "… skip this task": the cancel is the whole ask, trailing nothing new.
  if (
    /\b(bỏ qua|bo qua|skip|ignore)\s+(task|issue|work|job|này|nay|this|that)\b[^.]*$/u.test(text)
  ) {
    return true;
  }
  return false;
}

/**
 * The short id a team chat message is shown with to agents (`m4f2a9c`), so `team_send` can answer
 * one with `reply` without copying its text. Taken from the end of the message id, where its
 * random part is.
 */
export function teamMessageRef(messageId: string): string {
  return `m${messageId
    .replace(/[^a-z0-9]/gi, "")
    .slice(-6)
    .toLowerCase()}`;
}

/** The message a `reply` names, matched with or without its `#`; null when none or several do. */
export function findTeamMessageByRef<M extends { readonly id: string }>(
  messages: ReadonlyArray<M>,
  ref: string,
): M | null {
  const wanted = ref.trim().replace(/^#/, "").toLowerCase();
  if (wanted === "") return null;
  const found = messages.filter((message) => teamMessageRef(message.id) === wanted);
  return found.length === 1 ? found[0]! : null;
}

// `@name: what to do` at the start of a line; `@all:` is a mention, never a task.
const SEND_TASK_LINE = /^[ \t]*[-*]?[ \t]*@([^:@\n]{1,80}?):[ \t]*(\S.*)$/;

/**
 * The tasks in a team_send message: one per `@name: what to do` line. The other lines are a brief
 * every task shares, so a manager writes it once instead of once per member. Each task is its own
 * line first (its headline and issue number), then the brief.
 */
export function teamSendTasks(message: string): {
  readonly brief: string;
  readonly tasks: ReadonlyArray<{ readonly to: string; readonly task: string }>;
} {
  const lines: Array<{ readonly to: string; readonly line: string }> = [];
  const rest: string[] = [];
  let fence = false;
  for (const line of message.split(/\r?\n/)) {
    if (/^\s*(```|~~~)/.test(line)) fence = !fence;
    const match = fence ? null : SEND_TASK_LINE.exec(line);
    const to = match?.[1]?.trim() ?? "";
    if (match === null || to === "" || to.toLowerCase() === "all") {
      rest.push(line);
      continue;
    }
    lines.push({ to, line: match[2]!.trim() });
  }
  const brief = rest
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  return {
    brief,
    tasks: lines.map(({ to, line }) => ({
      to,
      task: brief === "" ? line : `${line}\n\n${brief}`,
    })),
  };
}

/**
 * The tasks a team_send's lines hand out. A line for a member the same call gives a board card is
 * that card's message, not a second task (`@Dev: card #5 ...` next to
 * `tasks: [{ card: 5, to: "Dev" }]`): those come back as `cardLines`.
 */
export function teamSendLineTasks(
  message: string,
  cards: ReadonlyArray<{ readonly card: number; readonly to: string }>,
): ReturnType<typeof teamSendTasks> & {
  readonly cardLines: ReturnType<typeof teamSendTasks>["tasks"];
} {
  const plain = (name: string) => name.trim().replace(/^@/, "").trim().toLowerCase();
  const { brief, tasks } = teamSendTasks(message);
  const onCard = (line: (typeof tasks)[number]) => {
    const given = cards.filter((entry) => plain(entry.to) === plain(line.to));
    const named = cardReference(line.task.split("\n", 1)[0]!);
    return given.length > 0 && (named === null || given.some((entry) => entry.card === named));
  };
  return {
    brief,
    tasks: tasks.filter((line) => !onCard(line)),
    cardLines: tasks.filter(onCard),
  };
}

const issueNumbers = (text: string) =>
  [...text.matchAll(/(?<!\bPRs?\s*|\bpull requests?\s*)#(\d{1,6})\b/gi)].map((match) => match[1]!);

/**
 * Whether a message asks for work other than an existing card's: the first issue or card it names
 * is not the card's own, nor one in the first line of the card that names an issue. "Continue"
 * names nothing.
 */
export function namesOtherWork(
  message: string,
  existing: { readonly title: string; readonly card?: number },
): boolean {
  const wanted = issueNumbers(message)[0];
  if (wanted === undefined) return false;
  if (Number(wanted) === existing.card) return false;
  const own = existing.title
    .split("\n")
    .map((line) => issueNumbers(line).filter((number) => Number(number) !== existing.card))
    .find((numbers) => numbers.length > 0);
  return own !== undefined && !own.includes(wanted);
}

/**
 * Off for now: nothing in To do goes to a member by itself. Cards go out only by hand, with
 * team_send or the user's Send now, and the tools that queue work for members are hidden.
 */
export const TEAM_AUTO_HANDOUT: boolean = false;
