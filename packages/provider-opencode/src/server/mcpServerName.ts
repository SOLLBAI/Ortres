import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";
import * as Hex from "effect/encoding/Hex";

/**
 * Models see each tool as `<server>_<tool>`, and some providers refuse the whole request when one is
 * over 64 chars. This leaves 33 for the tool, the length of the longest one.
 */
const MAX_SERVER_NAME_LENGTH = 30;

/** The thread's T3 MCP server name on a shared OpenCode server; long thread IDs are hashed. */
export const t3McpServerName = Effect.fn("t3McpServerName")(function* (threadId: string) {
  const name = `t3-code-${threadId.replaceAll(/[^a-zA-Z0-9_-]/g, "_")}`;
  if (name.length <= MAX_SERVER_NAME_LENGTH) return name;
  const crypto = yield* Digest.Digest;
  const digest = yield* crypto
    .digest(Digest.sha256, new TextEncoder().encode(threadId))
    .pipe(Effect.orDie);
  return `t3-code-${Hex.encode(digest).slice(0, 16)}`;
});
