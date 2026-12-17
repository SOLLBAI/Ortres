import { describe, expect, it } from "vite-plus/test";

import { TEAM_SESSION_THREAD_TAG } from "./agentsWorkspace/teamSessionTag";
import { filterSidebarV2VisibleThreads } from "./Sidebar.logic";

const lineage = {
  parentThreadId: null,
  relationshipToParent: null,
  rootThreadId: null,
  sideChat: false,
  workflowStep: false,
} as never;

const thread = (
  id: string,
  tags?: ReadonlyArray<string>,
  projectId = "project",
  archivedAt: string | null = null,
) => ({
  id: id as never,
  environmentId: "env" as never,
  projectId,
  archivedAt,
  lineage,
  ...(tags === undefined ? {} : { tags }),
});

describe("chat sidebar and team sessions", () => {
  it("leaves out the threads team members run in", () => {
    const visible = filterSidebarV2VisibleThreads(
      [thread("chat"), thread("team", [TEAM_SESSION_THREAD_TAG]), thread("other", ["x"])],
      null,
      new Set(),
    );
    expect(visible.map((entry) => entry.id)).toEqual(["chat", "other"]);
  });
});
