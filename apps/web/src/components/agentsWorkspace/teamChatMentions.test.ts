import { describe, expect, it } from "vite-plus/test";

import {
  handoffsBeforeAnswer,
  linkMemberMentions,
  splitMemberMentions,
  withoutLeadingMention,
  cardMentionNumber,
  linkCardMentions,
} from "./teamChatMentions";
import type { WorkspaceMessage } from "./types";

const members = [
  { id: "agent-1", name: "Kilo Code 1" },
  { id: "agent-10", name: "Kilo Code 10" },
  { id: "agent-8", name: "Kilo Code 8" },
];

function message(id: string, fields: Partial<WorkspaceMessage>): WorkspaceMessage {
  return { id, role: "agent", text: id, at: "2026-12-06T15:09:43.000Z", ...fields };
}

describe("withoutLeadingMention", () => {
  it("drops the tag that routed the message", () => {
    expect(withoutLeadingMention("@Kilo Code 9 continue", "Kilo Code 9")).toBe("continue");
    expect(withoutLeadingMention("  @kilo code 9, làm tiếp", "Kilo Code 9")).toBe("làm tiếp");
  });

  it("keeps a tag in the middle, a longer name, and a message that is only the tag", () => {
    expect(withoutLeadingMention("hey @Kilo Code 9 go", "Kilo Code 9")).toBe("hey @Kilo Code 9 go");
    expect(withoutLeadingMention("@Kilo Code 10 go", "Kilo Code 1")).toBe("@Kilo Code 10 go");
    expect(withoutLeadingMention("@Kilo Code 9", "Kilo Code 9")).toBe("@Kilo Code 9");
  });
});

describe("member mentions", () => {
  it("links mentions outside code, matching the longest name", () => {
    const linked = linkMemberMentions(
      "@Kilo Code 10 fix it, then tell @Kilo Code 8. `@Kilo Code 1` stays",
      members,
    );
    expect(linked).toBe(
      "[@Kilo Code 10](t3-context://v1/team-member/agent-10) fix it, then tell [@Kilo Code 8](t3-context://v1/team-member/agent-8). `@Kilo Code 1` stays",
    );
    expect(linkMemberMentions("mail a@Kilo Code 1", members)).toBe("mail a@Kilo Code 1");
  });

  it("splits plain text into text and tags", () => {
    expect(splitMemberMentions("ask @kilo code 1 now", members)).toEqual([
      { text: "ask " },
      { text: "@kilo code 1", memberId: "agent-1" },
      { text: " now" },
    ]);
  });
});

describe("handoffsBeforeAnswer", () => {
  it("moves a manager's answer after the hand-offs it made", () => {
    const user = message("user", { role: "user" });
    const answer = message("answer", { senderId: "agent-8", final: true, replyToId: "user" });
    const note = message("note", { role: "system" });
    const toFive = message("to-5", { senderId: "agent-8", recipientId: "agent-5" });
    const toTen = message("to-10", { senderId: "agent-8", recipientId: "agent-10" });
    const ordered = handoffsBeforeAnswer([user, answer, note, toFive, toTen]);
    expect(ordered.map((m) => m.id)).toEqual(["user", "note", "to-5", "to-10", "answer"]);
  });

  it("leaves an answer without hand-offs where it is", () => {
    const answer = message("answer", { senderId: "agent-8", final: true });
    const other = message("other", { senderId: "agent-5", final: true });
    expect(handoffsBeforeAnswer([answer, other]).map((m) => m.id)).toEqual(["answer", "other"]);
  });
});

describe("card #N in the team chat", () => {
  it("links cards on the board, but not issue numbers, unknown cards or code", () => {
    const linked = linkCardMentions(
      "Review card #5 (issue #565); card #9 is gone. `card #5`",
      new Set([5]),
    );
    expect(linked).toBe(
      "Review [card #5](t3-context://v1/team-card/5) (issue #565); card #9 is gone. `card #5`",
    );
    expect(cardMentionNumber({ kind: "team-card", contextId: "5" })).toBe(5);
    expect(cardMentionNumber({ kind: "team-member", contextId: "5" })).toBe(null);
  });
});
