import { describe, expect, it } from "@effect/vitest";
import type * as EffectAcpSchema from "effect-acp/compat";

import { isKiloAcpAgent } from "../settings.ts";
import { makeKiloCompactionNormalizer } from "./kiloCompaction.ts";

const SESSION = "ses_1";
type Update = EffectAcpSchema.SessionNotification["update"];

const chunk = (messageId: string, text: string): Update => ({
  sessionUpdate: "agent_message_chunk",
  messageId,
  content: { type: "text", text },
});
const USAGE: Update = { sessionUpdate: "usage_update", used: 500, size: 32_000 };

const run = (updates: ReadonlyArray<Update>) => {
  const normalize = makeKiloCompactionNormalizer();
  return updates.flatMap((update) =>
    normalize({ sessionId: SESSION, update }).map((notification) => notification.update),
  );
};
const replies = (updates: ReadonlyArray<Update>) => {
  const text = new Map<string, string>();
  for (const update of updates) {
    if (update.sessionUpdate !== "agent_message_chunk" || update.content.type !== "text") continue;
    const id = update.messageId ?? "";
    text.set(id, (text.get(id) ?? "") + update.content.text);
  }
  return Object.fromEntries(text);
};

describe("makeKiloCompactionNormalizer", () => {
  // The chunks Kilo 7.10 sent for a session that compacted before answering.
  const SUMMARY = ["## Obj", "ective", "\n- Do ", "the th", "ing\n\n#", "# Impo", "rtant\n- a\n"];

  it("turns a compaction summary into a compaction and keeps the reply after it", () => {
    const updates = run([
      ...SUMMARY.map((text) => chunk("summary", text)),
      chunk("answer", "Answer"),
      chunk("answer", " 3."),
      USAGE,
    ]);
    expect(replies(updates)).toEqual({ answer: "Answer 3." });
    const completed = updates.filter((update) => update.sessionUpdate === "compaction_update");
    expect(completed).toEqual([
      {
        sessionUpdate: "compaction_update",
        compactionId: "summary",
        status: "completed",
        summary: [{ type: "text", text: SUMMARY.join("") }],
      },
    ]);
    expect(updates.indexOf(completed[0]!)).toBeLessThan(
      updates.findIndex((update) => update.sessionUpdate === "agent_message_chunk"),
    );
  });

  it("completes a /compact, which ends without a reply", () => {
    const updates = run([...SUMMARY.map((text) => chunk("summary", text)), USAGE]);
    expect(replies(updates)).toEqual({});
    expect(updates.slice(-2)).toMatchObject([{ status: "completed" }, USAGE]);
  });

  it("does not count a summary cut off at its start as a compaction", () => {
    expect(run([chunk("summary", "## Objective\n- Do the"), USAGE])).toMatchObject([
      { sessionUpdate: "compaction_summary_chunk" },
      { sessionUpdate: "compaction_update", status: "cancelled" },
      USAGE,
    ]);
  });

  it("leaves ordinary replies whole, headings included", () => {
    expect(
      replies(
        run([
          chunk("a", "##"),
          chunk("a", " Objectives\n- one"),
          chunk("b", "Plain"),
          chunk("c", "#"),
          USAGE,
        ]),
      ),
    ).toEqual({ a: "## Objectives\n- one", b: "Plain", c: "#" });
  });
});

describe("isKiloAcpAgent", () => {
  it("knows Kilo from the registry and as a local binary", () => {
    const local = { source: "local" as const, agentId: "", commandPath: "C:\\x\\bin\\kilo.exe" };
    expect(isKiloAcpAgent(local)).toBe(true);
    expect(isKiloAcpAgent({ source: "registry", agentId: "kilo", commandPath: "" })).toBe(true);
    expect(isKiloAcpAgent({ ...local, commandPath: "/usr/bin/opencode" })).toBe(false);
  });
});
