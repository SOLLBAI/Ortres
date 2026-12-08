import { describe, expect, it } from "vite-plus/test";

import type { WorkspaceAgent } from "./types";
import { workingRows, type WorkingMember } from "./WorkingMembersBar";

const agent = (id: string) => ({ id, name: id }) as WorkspaceAgent;
const member = (requestId: string, agentId: string, stopping = false): WorkingMember => ({
  requestId,
  agent: agent(agentId),
  isManager: agentId === "lead",
  stopping,
});

describe("workingRows", () => {
  it("shows a member once while a second message queues behind its run", () => {
    const rows = workingRows([
      member("req-1", "lead"),
      member("req-2", "lead"),
      member("req-3", "dev"),
    ]);
    expect(rows.map((row) => [row.agent.id, row.requestId, row.requestIds])).toEqual([
      ["lead", "req-1", ["req-1", "req-2"]],
      ["dev", "req-3", ["req-3"]],
    ]);
  });

  it("is stopping only once every request of the member is", () => {
    expect(workingRows([member("a", "lead", true), member("b", "lead")])[0]?.stopping).toBe(false);
    expect(workingRows([member("a", "lead", true), member("b", "lead", true)])[0]?.stopping).toBe(
      true,
    );
  });
});
