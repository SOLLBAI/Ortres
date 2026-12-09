import { describe, expect, it } from "vite-plus/test";
import { EnvironmentId, MessageId, ThreadId } from "@t3tools/contracts";
import { serializeAssistantCitation } from "@t3tools/shared/assistantCitations";
import {
  ATTACHMENT_ONLY_BOOTSTRAP_PROMPT,
  formatComposerContextReference,
  toComposerContextId,
} from "@t3tools/shared/composerContextReferences";

import { deriveTimelineMinimapItems, resolveTimelineMinimapPreview } from "./timelineMinimapItems";

describe("deriveTimelineMinimapItems", () => {
  it.each(["", "Ultrathink:\n"])(
    "omits bootstrap text from the minimap label and tooltip (%j)",
    (prefix) => {
      const at = "2026-10-01T00:00:00Z";
      const items = deriveTimelineMinimapItems([
        {
          kind: "message",
          id: "image-only",
          createdAt: at,
          showAssistantMeta: false,
          showAssistantCopyButton: false,
          assistantCopyStreaming: false,
          message: {
            id: MessageId.make("image-only"),
            role: "user",
            text: prefix + ATTACHMENT_ONLY_BOOTSTRAP_PROMPT,
            runId: null,
            streaming: false,
            createdAt: at,
            updatedAt: at,
          },
        },
      ]);
      expect(items).toEqual([{ id: "image-only", rowIndex: 0, userText: "", assistantText: null }]);
      expect(resolveTimelineMinimapPreview(items[0]!)?.userText).toBeNull();
    },
  );
});

const at = "2026-10-01T00:00:00Z";

function userRow(index: number, text: string) {
  const id = `turn-${index}`;
  return {
    kind: "message",
    id,
    createdAt: at,
    showAssistantMeta: false,
    showAssistantCopyButton: false,
    assistantCopyStreaming: false,
    message: {
      id: MessageId.make(id),
      role: "user",
      text,
      runId: null,
      streaming: false,
      createdAt: at,
      updatedAt: at,
    },
  } as never;
}

describe("deriveTimelineMinimapItems paging", () => {
  it("keeps only the latest page of prompts, then adds the next page", () => {
    const rows = Array.from({ length: 40 }, (_, index) => userRow(index, `Prompt ${index}`));

    const latest = deriveTimelineMinimapItems(rows, { pageSize: 15 });
    expect(latest).toHaveLength(15);
    expect(latest[0]?.id).toBe("turn-25");
    expect(latest.at(-1)?.id).toBe("turn-39");

    const next = deriveTimelineMinimapItems(rows, { pageSize: 30 });
    expect(next).toHaveLength(30);
    expect(next[0]?.id).toBe("turn-10");
    expect(next.at(-1)?.id).toBe("turn-39");
  });

  it("keeps every prompt when the thread is shorter than a page", () => {
    const rows = Array.from({ length: 7 }, (_, index) => userRow(index, `Prompt ${index}`));
    expect(deriveTimelineMinimapItems(rows, { pageSize: 15 })).toHaveLength(7);
  });

  it("skips the brief, hand-offs, digests and recovery prompts in team sessions", () => {
    const rows = [
      userRow(0, "You are @Kilo Code 8, the team manager."),
      userRow(1, "[@Kilo Code 8 asked you in the team chat]\nFix the rail."),
      userRow(2, "[New replies to you; still working: @Dev]"),
      userRow(3, "[Everyone you asked has replied]"),
      userRow(4, "Message from @Kilo Code 8 in the team chat"),
      userRow(5, "Add a tooltip to the rail button"),
    ];

    expect(
      deriveTimelineMinimapItems(rows, { skipAppWritten: true }).map((item) => item.id),
    ).toEqual(["turn-5"]);
    expect(deriveTimelineMinimapItems(rows)).toHaveLength(6);
  });
});

describe("resolveTimelineMinimapPreview", () => {
  it("previews a thread autolink as prose, not its URL", () => {
    const preview = resolveTimelineMinimapPreview({
      id: "turn-1",
      rowIndex: 0,
      userText: null,
      assistantText:
        "Started <t3-thread://v2/env-1/thread-1> and [Fix CI](t3-thread://v2/env-1/t2).",
    });
    expect(preview?.assistantText).toBe("Started a thread and Fix CI.");
  });

  it("previews a quote, a context chip and a file link in the user's message as their text", () => {
    const quote = serializeAssistantCitation({
      version: 1,
      environmentId: EnvironmentId.make("env-1"),
      threadId: ThreadId.make("thread-1"),
      messageId: MessageId.make("assistant-1"),
      text: "The cache misses on a cold start.",
      start: 0,
      end: 33,
      prefix: "",
      suffix: "",
    });
    const file = formatComposerContextReference({
      kind: "file",
      contextId: toComposerContextId("readme"),
      label: "README.md",
    });
    const preview = resolveTimelineMinimapPreview({
      id: "turn-1",
      rowIndex: 0,
      userText: `${quote}\nWhere do ${file} and [math.ts](src/math.ts) cover this?`,
      assistantText: null,
    });
    expect(preview?.userText).toBe(
      "The cache misses on a cold start. Where do README.md and math.ts cover this?",
    );
  });
});
