import { describe, expect, it } from "vite-plus/test";

import {
  TEAM_DUPLICATE_WORK_CHECK,
  isCancelOnlyTask,
  primaryIssueReference,
  sameTeamWork,
} from "./teamWork.ts";

describe("sameTeamWork", () => {
  it.skipIf(!TEAM_DUPLICATE_WORK_CHECK)(
    "matches the same text, whatever its case and spacing",
    () => {
      expect(sameTeamWork("Write the  release notes", "write the release notes\n")).toBe(true);
      expect(sameTeamWork("Write the release notes", "Write the changelog")).toBe(false);
    },
  );

  it.skipIf(!TEAM_DUPLICATE_WORK_CHECK)("matches tasks that name the same issue first", () => {
    const first =
      "Fix GitHub issue #565 on SOLLBAI/Ortres: 'Timeline minimap…'. Branch: fix/issue-565";
    const again = "Continue issue #565 from where it stopped; see #531 for the pattern.";
    expect(sameTeamWork(first, again)).toBe(true);
    expect(sameTeamWork(first, "Fix issue #531, like #565 did")).toBe(false);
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
