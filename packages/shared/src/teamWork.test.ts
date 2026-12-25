import { describe, expect, it } from "vite-plus/test";

import {
  cardReference,
  isCancelOnlyTask,
  namesOtherWork,
  primaryIssueReference,
  sameCardWork,
  sameTeamWork,
  teamSendLineTasks,
} from "./teamWork.ts";

describe("work on one board card", () => {
  it("reads a card only where the work names it, never an issue number", () => {
    expect(cardReference("Review card #5: the login fix")).toBe(5);
    expect(cardReference("CARD#12 again")).toBe(12);
    expect(cardReference("Fix GitHub issue #565")).toBe(null);
    expect(cardReference("discard #5")).toBe(null);
  });

  it("matches only work naming the same card, so look-alike work is never refused", () => {
    expect(sameTeamWork("card #5: dark theme", "Continue card #5")).toBe(true);
    expect(sameTeamWork("Fix issue #565", "Continue issue #565")).toBe(false);
    expect(sameTeamWork("Build UI variant A", "Build UI variant A")).toBe(false);
    expect(sameCardWork({ title: "Fix the login", card: 5 }, "Review card #5")).toBe(true);
    expect(sameCardWork({ title: "Fix the login", card: 4 }, "Review card #5")).toBe(false);
  });

  it("never matches empty work", () => {
    expect(sameTeamWork("", "")).toBe(false);
    expect(sameTeamWork("  ", "#1")).toBe(false);
  });

  it("reads the first issue number, not colours or anchors", () => {
    expect(primaryIssueReference("Fix #12 then #13")).toBe("12");
    expect(primaryIssueReference("Use colour&#35; and a#b")).toBe(null);
    expect(primaryIssueReference("No issue here")).toBe(null);
  });
});

describe("isCancelOnlyTask", () => {
  it("catches the cancel messages a manager once queued as work", () => {
    expect(isCancelOnlyTask("HỦY task #565 — bỏ qua task này, đừng làm nữa")).toBe(true);
    expect(isCancelOnlyTask("cancel-531: cancel this task")).toBe(true);
    expect(isCancelOnlyTask("Cancel issue #531 please")).toBe(true);
    expect(isCancelOnlyTask("Stop working on the release notes")).toBe(true);
    expect(isCancelOnlyTask("bỏ qua task này")).toBe(true);
    expect(isCancelOnlyTask("Please skip this task")).toBe(true);
  });

  it("lets real work through, even when it mentions cancelling something else", () => {
    expect(isCancelOnlyTask("Fix issue #565: timeline minimap")).toBe(false);
    expect(isCancelOnlyTask("Cancel the old job and start the new one")).toBe(false);
    expect(isCancelOnlyTask("Write the release notes")).toBe(false);
    expect(isCancelOnlyTask("")).toBe(false);
  });
});

describe("a team_send that names a card twice", () => {
  const message = "Follow the rules.\n@Kilo Code 2: card #148 port it\n@Kilo Code 3: card #149";

  it("takes a line about the card given to that member as the card's message, not a second task", () => {
    const { tasks, cardLines } = teamSendLineTasks(message, [
      { card: 148, to: "Kilo Code 2" },
      { card: 149, to: "@kilo code 3" },
    ]);
    expect(tasks).toEqual([]);
    expect(cardLines.map((line) => line.to)).toEqual(["Kilo Code 2", "Kilo Code 3"]);
  });

  it("still counts a line with another card, or for another member, as its own task", () => {
    const { tasks } = teamSendLineTasks(message, [{ card: 150, to: "Kilo Code 2" }]);
    expect(tasks.map((line) => line.to)).toEqual(["Kilo Code 2", "Kilo Code 3"]);
  });
});

describe("namesOtherWork", () => {
  const card = {
    title: "Port issue #2705 (triage). See GitHub issue #2705.\nAfter #2690.",
    card: 19,
  };

  it("is true only when the message names an issue or card the task is not about", () => {
    expect(namesOtherWork("Port issue #2690: textGeneration", card)).toBe(true);
    expect(namesOtherWork("continue", card)).toBe(false);
    expect(namesOtherWork("tiếp tục #2705 đi", card)).toBe(false);
    expect(namesOtherWork("continue card #19", card)).toBe(false);
    expect(namesOtherWork("see PR #3830 first", card)).toBe(false);
  });

  it("reads the whole text when the first line names only the card", () => {
    expect(namesOtherWork("#2705", { title: "card #19: go\n\nFix #2705", card: 19 })).toBe(false);
  });
});
