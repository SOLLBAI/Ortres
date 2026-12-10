import { describe, expect, it } from "vite-plus/test";

import { quotedIssueReferences } from "./issueReferences.ts";

describe("quotedIssueReferences", () => {
  it("reads an issue number with its quoted title", () => {
    expect(quotedIssueReferences("Fix issue #565: 'Timeline minimap glitches'")).toEqual([
      { key: "565", quotedTitle: "Timeline minimap glitches" },
    ]);
  });

  it("does not read a Branch line as the issue's title", () => {
    const task = [
      "Continue issue #531. Branch: fix/issue-531-threads-rail-button 'Threads rail button'",
      "Fix issue #531: 'Threads rail renders half the threads'",
    ].join("\n");
    expect(quotedIssueReferences(task)).toEqual([
      { key: "531", quotedTitle: "Threads rail renders half the threads" },
    ]);
  });
});
