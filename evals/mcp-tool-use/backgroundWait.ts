/**
 * ortresd's `t3_background_wait` over a Claude session. Only the session is the eval's: like
 * Claude's adapter, it matches task IDs against the running background work the case lists in
 * `world.backgroundTasks`.
 */
import * as Effect from "effect/Effect";

import { askT3, liveThreadShell } from "./t3-source.ts";

const threadId = "mcp-tool-use-eval";
const providerThreadId = "provider-thread:mcp-tool-use-eval";
const providerSessionId = "provider-session:mcp-tool-use-eval";

/** What ortresd reads of the eval's Claude session while it answers. */
const session = (running: ReadonlyArray<string>) => (method: string, payload: unknown) => {
  const input = payload as { readonly taskIds: ReadonlyArray<string> };
  const createdAt = "2026-01-01T00:00:00.000Z";
  switch (method) {
    case "threadShell":
      return Effect.succeed(liveThreadShell(threadId, "claudeAgent"));
    case "threadRecords":
      return Effect.succeed({
        thread: { id: threadId, deletedAt: null, activeProviderThreadId: providerThreadId },
        providerThreads: [
          {
            id: providerThreadId,
            driver: "claudeAgent",
            providerInstanceId: "claudeAgent",
            providerSessionId,
            appThreadId: threadId,
            nativeThreadRef: {
              driver: "claudeAgent",
              nativeId: "native-thread",
              strength: "strong",
            },
            pendingBackgroundTasks: running.map((taskId) => ({ taskId, kind: "command" })),
            createdAt,
            updatedAt: createdAt,
          },
        ],
      });
    case "awaitBackgroundTasks":
      return Effect.succeed({
        matched: [...new Set(input.taskIds)].filter((id) => running.includes(id)),
      });
    default:
      return Effect.die(new Error(`t3_background_wait asked for ${method}.`));
  }
};

/** Calls T3's `t3_background_wait` with `running` as the session's running background task IDs. */
export const makeBackgroundWait = (running: ReadonlyArray<string>) =>
  Effect.succeed((input: unknown) =>
    askT3<{ readonly text: string; readonly isError: boolean }>(
      "mcpTool",
      { tool: "t3_background_wait", input },
      session(running),
    ).pipe(Effect.map(({ text, isError }) => ({ text, isError }))),
  );
export type BackgroundWait = Effect.Success<ReturnType<typeof makeBackgroundWait>>;
