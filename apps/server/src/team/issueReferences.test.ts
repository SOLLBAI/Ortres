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

  it("does not read a closing code-span backtick as the start of a title", () => {
    const task = [
      "GitHub issue #661: Plugins: /api/m3-plugins has no authentication",
      "4) Commit referencing the issue (e.g. `fix: <plain-language fix> (#661)`), then PUSH the branch.",
      'Open a PR with --body "... Closes #661 ..."',
    ].join("\n");
    expect(quotedIssueReferences(task)).toEqual([]);
  });

  it("reads a title introduced by a dash", () => {
    expect(quotedIssueReferences('Issue #42 — "Sidebar loses scroll position"')).toEqual([
      { key: "42", quotedTitle: "Sidebar loses scroll position" },
    ]);
  });
});
