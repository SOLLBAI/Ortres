import { describe, expect, it } from "vite-plus/test";

import { primaryIssueReference, sameTeamWork } from "./teamWork.ts";

describe("sameTeamWork", () => {
  it("matches the same text, whatever its case and spacing", () => {
    expect(sameTeamWork("Write the  release notes", "write the release notes\n")).toBe(true);
    expect(sameTeamWork("Write the release notes", "Write the changelog")).toBe(false);
  });

  it("matches tasks that name the same issue first", () => {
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
