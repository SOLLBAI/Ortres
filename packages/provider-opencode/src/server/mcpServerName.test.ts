import { T3_MCP_TOOL_NAMES } from "@ortres/shared/t3McpToolPresentation";
import { assert, describe, it } from "@effect/vitest";
import * as Digest from "effect/crypto/Digest";
import * as Effect from "effect/Effect";

import { t3McpServerName } from "./mcpServerName.ts";

describe("t3McpServerName", () => {
  // regression: Meta's API refused every message of a Kilo thread, "`name` must be at most 64
  // characters, got 66", because the server name held the whole thread id
  it.effect("keeps every tool's full name within the 64 characters providers accept", () =>
    Effect.gen(function* () {
      for (const threadId of [
        "a06bd23b-26dd-444a-b07c-c22ff4f7bd1e",
        "thread:short",
        "t".repeat(22),
        "t".repeat(23),
        "t".repeat(200),
      ]) {
        const server = yield* t3McpServerName(threadId);
        for (const tool of T3_MCP_TOOL_NAMES) {
          assert.isAtMost(`${server}_${tool}`.length, 64, `${server}_${tool}`);
        }
      }
    }).pipe(Effect.provide(Digest.layerWebCrypto)),
  );
});
