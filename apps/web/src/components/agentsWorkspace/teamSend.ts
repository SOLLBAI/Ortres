import type { SessionTurnView } from "./groupChat";

/** A team_send call: a message for the team chat, maybe answering an earlier one. */
export interface TeamSend {
  readonly message: string;
  /** The short id of the message it answers (teamMessageRef), as the agent wrote it. */
  readonly reply?: string;
  /** Board cards it hands out by number, one member each. */
  readonly tasks?: ReadonlyArray<{ readonly card: number; readonly to: string }>;
  /** Where every task it hands out runs; left out, the team's setting decides. */
  readonly worktree?: boolean;
}

// Harnesses name MCP tools differently: "t3-code.team_send", "mcp__t3-code__team_send",
// and Kilo's "t3-code_team_send".
export const SEND_TOOL = /(?:^|\.|__|t3-code_)team_send$/i;

/** The team_send calls the server accepted in the run, in order. */
export function runSends(view: SessionTurnView, runId: string): ReadonlyArray<TeamSend> {
  return (view.turnItems ?? []).flatMap((item): ReadonlyArray<TeamSend> => {
    if (item.runId !== runId || item.type !== "dynamic_tool" || item.status === "failed") return [];
    if (!SEND_TOOL.test(item.toolName ?? "")) return [];
    const input = (item.input ?? {}) as {
      readonly message?: unknown;
      readonly reply?: unknown;
      readonly tasks?: unknown;
      readonly worktree?: unknown;
    };
    const message = typeof input.message === "string" ? input.message.trim() : "";
    if (message === "") return [];
    const reply = typeof input.reply === "string" ? input.reply.trim() : "";
    const tasks = Array.isArray(input.tasks)
      ? input.tasks.flatMap((entry: unknown) => {
          const { card, to } = (entry ?? {}) as { readonly card?: unknown; readonly to?: unknown };
          const name = typeof to === "string" ? to.replace(/^@/, "").trim() : "";
          return typeof card === "number" && Number.isInteger(card) && card > 0 && name !== ""
            ? [{ card, to: name }]
            : [];
        })
      : [];
    return [
      {
        message,
        ...(reply === "" ? {} : { reply }),
        ...(tasks.length === 0 ? {} : { tasks }),
        ...(typeof input.worktree === "boolean" ? { worktree: input.worktree } : {}),
      },
    ];
  });
}

/** `@all`, which the manager writes to reach every member but itself. */
export const MENTION_ALL = /(^|[^\p{L}\p{N}_@])@all(?![\p{L}\p{N}_-])/iu;
