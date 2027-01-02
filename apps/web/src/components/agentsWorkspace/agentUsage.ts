import type { WorkspaceAgent } from "./types";

export interface AgentUsage {
  readonly usedTokens: number;
  readonly maxTokens: number | null;
}

type UsageReport = {
  readonly usedTokens?: number;
  readonly maxTokens?: number | null;
  readonly updatedAt?: string;
};

export type UsageThread = {
  readonly contextUsage?: UsageReport | null;
  readonly tokenUsage?: UsageReport | null;
  readonly activeProviderThreadId?: string | null;
  readonly providerThreads?: ReadonlyArray<{
    readonly id?: string;
    readonly updatedAt?: string;
    readonly contextUsage?: UsageReport | null;
  }>;
  readonly providerTurns?: ReadonlyArray<{
    readonly updatedAt?: string;
    readonly completedAt?: string | null;
    readonly tokenUsage?: UsageReport | null;
  }>;
};

function reportOf(value: UsageReport | null | undefined): AgentUsage | null {
  if (value === null || value === undefined || typeof value.usedTokens !== "number") return null;
  return {
    usedTokens: Math.max(0, value.usedTokens),
    maxTokens: typeof value.maxTokens === "number" && value.maxTokens > 0 ? value.maxTokens : null,
  };
}

function timeOf(value: string | null | undefined): number {
  return value === null || value === undefined ? 0 : Date.parse(value) || 0;
}

/** The newest context report of a thread, from its shell or full projection. */
export function threadUsage(thread: UsageThread | null | undefined): AgentUsage | null {
  if (thread === null || thread === undefined) return null;
  const direct = reportOf(thread.contextUsage) ?? reportOf(thread.tokenUsage);
  if (direct !== null) return direct;
  const providerThreads = thread.providerThreads ?? [];
  const reports = providerThreads
    .map((provider) => ({
      id: provider.id,
      at: timeOf(provider.contextUsage?.updatedAt ?? provider.updatedAt),
      usage: reportOf(provider.contextUsage),
    }))
    .filter((report): report is { id: string | undefined; at: number; usage: AgentUsage } =>
      report.usage !== null,
    );
  const active = reports.find(
    (report) =>
      thread.activeProviderThreadId !== null &&
      thread.activeProviderThreadId !== undefined &&
      report.id === thread.activeProviderThreadId,
  );
  if (active !== undefined) return active.usage;
  const newest = reports.reduce<(typeof reports)[number] | null>(
    (best, report) => (best === null || report.at >= best.at ? report : best),
    null,
  );
  if (newest !== null) return newest.usage;
  const turns = (thread.providerTurns ?? [])
    .map((turn) => ({
      at: timeOf(turn.tokenUsage?.updatedAt ?? turn.completedAt ?? turn.updatedAt),
      usage: reportOf(turn.tokenUsage),
    }))
    .filter((report): report is { at: number; usage: AgentUsage } => report.usage !== null);
  return turns.reduce<(typeof turns)[number] | null>(
    (best, report) => (best === null || report.at >= best.at ? report : best),
    null,
  )?.usage ?? null;
}

/** A member's current and earlier sessions, each counted once and summed. */
export function memberUsage(
  member: Pick<WorkspaceAgent, "threadId" | "pastSessions">,
  threadById: (threadId: string) => UsageThread | null | undefined,
): AgentUsage | null {
  const ids = [member.threadId, ...(member.pastSessions ?? []).map((session) => session.threadId)];
  let total: AgentUsage | null = null;
  for (const id of new Set(ids)) {
    if (id === undefined || id === null) continue;
    const usage = threadUsage(threadById(id));
    if (usage === null) continue;
    total =
      total === null
        ? usage
        : {
            usedTokens: total.usedTokens + usage.usedTokens,
            maxTokens:
              total.maxTokens !== null && usage.maxTokens !== null
                ? total.maxTokens + usage.maxTokens
                : null,
          };
  }
  return total;
}

/** Tokens used by a team's current member sessions, for the team header. */
export function teamTokens(
  members: ReadonlyArray<Pick<WorkspaceAgent, "threadId">>,
  threadById: (threadId: string) => UsageThread | null | undefined,
): number | null {
  let total = 0;
  let found = false;
  for (const member of members) {
    if (member.threadId === undefined) continue;
    const usage = threadUsage(threadById(member.threadId));
    if (usage === null) continue;
    total += usage.usedTokens;
    found = true;
  }
  return found && total > 0 ? total : null;
}

function compactTokens(value: number): string {
  if (value < 1_000) return `${Math.round(value)}`;
  if (value < 10_000) return `${trimmed(value / 1_000, 1)}k`;
  if (value < 999_500) return `${Math.round(value / 1_000)}k`;
  return `${trimmed(value / 1_000_000, 1)}m`;
}

function trimmed(value: number, digits: number): string {
  const fixed = value.toFixed(digits);
  return fixed.includes(".") ? fixed.replace(/\.?0+$/, "") : fixed;
}

export function usageLabel(usage: AgentUsage): string {
  const short = compactTokens(usage.usedTokens);
  if (usage.maxTokens === null || usage.maxTokens <= 0) return short;
  const percent = Math.round(Math.min(100, Math.max(0, (usage.usedTokens / usage.maxTokens) * 100)));
  return `${short} / ${compactTokens(usage.maxTokens)} (${percent}%)`;
}

export function tokensLabel(count: number): string {
  return `${compactTokens(count)} tokens`;
}
