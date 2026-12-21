import { describe, expect, it } from "vite-plus/test";

import { boardColumn, latestTakeovers, splitIssueNumber, taskStatusTone } from "./teamTaskBoard";
import type { WorkspaceTask } from "./types";

const task = (id: string, extra: Partial<WorkspaceTask> = {}): WorkspaceTask => ({
  id,
  agentId: "a",
  title: id,
  status: "running",
  progress: 0,
  startedAt: "2026-01-01T10:00:00.000Z",
  finishedAt: null,
  result: "",
  assignedBy: "m",
  ...extra,
});

describe("team task board", () => {
  it("puts each status in its column; Checking stays empty", () => {
    expect(boardColumn("queued")).toBe("todo");
    expect(boardColumn("running")).toBe("working");
    expect(boardColumn("stopped")).toBe("needs-you");
    expect(boardColumn("failed")).toBe("needs-you");
    expect(boardColumn("completed")).toBe("done");
  });

  it("colors a card's dot from the shared palette", () => {
    expect(taskStatusTone("queued")).toBe("idle");
    expect(taskStatusTone("running")).toBe("running");
    expect(taskStatusTone("stopped")).toBe("needs-you");
    expect(taskStatusTone("failed")).toBe("failed");
    expect(taskStatusTone("completed")).toBe("done");
  });

  it("keeps only the newest take-over of a task", () => {
    const tasks = [
      task("a", { status: "stopped" }),
      task("takeover", { supersedes: "a", takeover: true }),
      task("handed-on", { supersedes: "takeover" }),
      task("other"),
      // Superseding a task that is not on the board hides nothing.
      task("orphan", { supersedes: "missing" }),
    ];
    expect(latestTakeovers(tasks).map((item) => item.id)).toEqual(["handed-on", "other", "orphan"]);
  });

  it("puts a title's issue number first", () => {
    expect(splitIssueNumber("#3749 Build the board")).toEqual({
      issue: "#3749",
      rest: "Build the board",
    });
    expect(splitIssueNumber("#12: Fix login")).toEqual({ issue: "#12", rest: "Fix login" });
    expect(splitIssueNumber("Fix login (#12)")).toEqual({ issue: "#12", rest: "Fix login" });
    expect(splitIssueNumber("Fix #12 login")).toEqual({ issue: "#12", rest: "Fix login" });
    expect(splitIssueNumber("Plain title")).toEqual({ issue: null, rest: "Plain title" });
    expect(splitIssueNumber("color#fff")).toEqual({ issue: null, rest: "color#fff" });
  });
});
