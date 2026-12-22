import type { AcpRegistrySettings } from "../settings.ts";
import { isLocalAcpSource } from "../settings.ts";
import { sessionUpdateIsReplay } from "@ortres/provider-acp/server/runtimeModel";
import type * as EffectAcpSchema from "effect-acp/compat";

type Notification = EffectAcpSchema.SessionNotification;

/** Kilo, from the registry or a local `kilo` binary. */
export function isKiloAgent(
  registryAgentId: string,
  settings: Pick<AcpRegistrySettings, "source" | "commandPath">,
): boolean {
  return (
    registryAgentId === "kilo" ||
    registryAgentId === "kilo-code" ||
    (isLocalAcpSource(settings.source) &&
      /^kilo(?:code)?(\.exe|\.cmd)?$/i.test(settings.commandPath.split(/[\\/]/).pop() ?? ""))
  );
}

/** Kilo's ACP server runs `/compact` but leaves it out of the commands it advertises. */
export const KILO_COMPACT_COMMAND: EffectAcpSchema.AvailableCommand = {
  name: "compact",
  description: "Summarize the conversation to free up context",
};

/** How Kilo's compaction template makes every summary start. */
const SUMMARY_OPENING = "## Objective\n- ";

interface OpenMessage {
  readonly messageId: string;
  text: string;
  /** `held` until the text shows whether it opens like a summary. */
  kind: "held" | "reply" | "summary";
}

/**
 * Kilo streams the summary of a compaction as an ordinary agent message, so it read as the
 * agent's answer and nothing recorded that the session was compacted. This turns such a message
 * into ACP compaction updates. A message is held back only while it could still be a summary.
 */
export function makeKiloCompactionNormalizer(): (
  notification: Notification,
) => ReadonlyArray<Notification> {
  const open = new Map<string, OpenMessage>();

  const close = (key: string, sessionId: string): ReadonlyArray<Notification> => {
    const message = open.get(key);
    open.delete(key);
    if (message === undefined || message.kind === "reply") return [];
    if (message.kind === "held") return [replyChunk(sessionId, message)];
    return [
      {
        sessionId,
        update: {
          sessionUpdate: "compaction_update",
          compactionId: message.messageId,
          // A summary cut off in its first section replaced nothing.
          status: message.text.includes("\n## ") ? "completed" : "cancelled",
          summary: [{ type: "text", text: message.text }],
        },
      },
    ];
  };

  return (notification) => {
    const { sessionId, update } = notification;
    // Replayed history never ends a message that is still streaming, or the other way round.
    const key = `${sessionIdKey(notification)}${sessionId}`;
    const current = open.get(key);
    switch (update.sessionUpdate) {
      case "agent_message_chunk": {
        const { messageId, content } = update;
        if (typeof messageId !== "string" || content.type !== "text") {
          return [...close(key, sessionId), notification];
        }
        const closed = current?.messageId === messageId ? [] : close(key, sessionId);
        const message = open.get(key) ?? { messageId, text: "", kind: "held" as const };
        open.set(key, message);
        if (message.kind === "reply") return [...closed, notification];
        message.text += content.text;
        if (message.kind === "summary") {
          return [...closed, summaryChunk(sessionId, messageId, content.text)];
        }
        if (message.text.startsWith(SUMMARY_OPENING)) {
          message.kind = "summary";
          return [...closed, summaryChunk(sessionId, messageId, message.text)];
        }
        if (SUMMARY_OPENING.startsWith(message.text)) return closed;
        message.kind = "reply";
        return [...closed, replyChunk(sessionId, message)];
      }
      case "agent_thought_chunk":
        return current !== undefined && update.messageId === current.messageId
          ? [notification]
          : [...close(key, sessionId), notification];
      case "tool_call":
      case "usage_update":
      case "user_message_chunk":
        return [...close(key, sessionId), notification];
      default:
        return [notification];
    }
  };
}

const sessionIdKey = (notification: Notification) =>
  sessionUpdateIsReplay(notification) ? "replay:" : "live:";

const replyChunk = (sessionId: string, message: OpenMessage): Notification => ({
  sessionId,
  update: {
    sessionUpdate: "agent_message_chunk",
    messageId: message.messageId,
    content: { type: "text", text: message.text },
  },
});

const summaryChunk = (sessionId: string, compactionId: string, text: string): Notification => ({
  sessionId,
  update: {
    sessionUpdate: "compaction_summary_chunk",
    compactionId,
    content: { type: "text", text },
  },
});
