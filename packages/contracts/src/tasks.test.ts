import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import { TaskStatus, TaskStatusInput } from "./tasks.ts";

const decodeTaskStatus = Schema.decodeUnknownSync(TaskStatus);
const decodeTaskStatusInput = Schema.decodeUnknownSync(TaskStatusInput);

describe("TaskStatus", () => {
  it("accepts every remaining status", () => {
    for (const status of [
      "todo",
      "in_progress",
      "in_review",
      "blocked",
      "done",
      "cancelled",
      "failed",
    ] as const) {
      expect(decodeTaskStatus(status)).toBe(status);
    }
  });

  it("rejects the removed backlog and completed statuses", () => {
    for (const status of ["backlog", "completed"]) {
      expect(() => decodeTaskStatus(status)).toThrow();
      expect(() => decodeTaskStatusInput({ id: "task:1", status })).toThrow();
    }
  });
});
