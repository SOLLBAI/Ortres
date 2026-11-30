import { describe, expect, it } from "vite-plus/test";

import type { WorkspaceAgent, WorkspaceEdge, WorkspaceGroup } from "./types";
import {
  derivePipeline,
  pipelineState,
  routeMention,
  teamLeader,
  teamStatus,
} from "./workspaceChat";

function agent(id: string, name: string, role: string, status: WorkspaceAgent["status"]) {
  return {
    id,
    name,
    role,
    specialization: role,
    instructions: "",
    status,
    progress: 0,
    currentTask: "",
    providerInstanceId: "",
    providerLabel: "",
    model: "",
    harness: "ACP",
    tools: [],
    skills: [],
    memory: "session",
    executionMode: "supervised",
    maxDelegationDepth: 2,
    parentId: null,
    groupId: "team",
    worktree: "",
    artifacts: [],
    color: "#5b8cff",
    x: 0,
    y: 0,
    collapsed: false,
    createdAt: "2026-01-01T00:00:00.000Z",
  } satisfies WorkspaceAgent;
}

function edge(source: string, target: string): WorkspaceEdge {
  return { id: `${source}-${target}`, source, target, kind: "delegation", condition: "always" };
}

describe("workspace chat logic", () => {
  it("derives pipeline stages from workflow edges", () => {
    const lead = agent("lead", "Lead", "Project Manager", "running");
    const backend = agent("backend", "Backend Agent", "Backend Agent", "planning");
    const frontend = agent("frontend", "Frontend Agent", "Frontend Agent", "idle");
    const qa = agent("qa", "QA Agent", "QA Agent", "idle");
    const stages = derivePipeline(
      [lead, backend, frontend, qa],
      [edge("lead", "backend"), edge("lead", "frontend"), edge("backend", "qa")],
    );

    expect(stages.map((stage) => stage.agent.id)).toEqual(["lead", "backend", "frontend", "qa"]);
    expect(stages.map((stage) => stage.state)).toEqual(["working", "planning", "queued", "queued"]);
  });

  it("keeps every member when the workflow has a cycle", () => {
    const a = agent("a", "A", "A", "idle");
    const b = agent("b", "B", "B", "idle");
    const stages = derivePipeline([a, b], [edge("a", "b"), edge("b", "a")]);
    expect(stages.map((stage) => stage.agent.id)).toEqual(["a", "b"]);
  });

  it("routes mentions by longest matching name and falls back to the leader", () => {
    const lead = agent("lead", "Lead", "Project Manager", "idle");
    const backend = agent("backend", "Backend Agent", "Backend Agent", "idle");
    const backendOps = agent("ops", "Backend Agent Ops", "DevOps Agent", "idle");

    expect(
      routeMention("@Backend Agent Ops check the deploy", [lead, backend, backendOps], lead.id),
    ).toEqual({ targetAgentId: "ops", mention: "Backend Agent Ops" });
    expect(
      routeMention("@Backend Agent ship the API", [lead, backend, backendOps], lead.id),
    ).toEqual({ targetAgentId: "backend", mention: "Backend Agent" });
    expect(routeMention("How is it going?", [lead, backend, backendOps], lead.id)).toEqual({
      targetAgentId: "lead",
      mention: null,
    });
  });

  it("resolves the explicit leader or the root member", () => {
    const lead = agent("lead", "Lead", "Project Manager", "idle");
    const member = { ...agent("member", "Member", "Backend Agent", "idle"), parentId: lead.id };
    const group: WorkspaceGroup = {
      id: "team",
      name: "Team",
      color: "#fff",
      collapsed: false,
      leaderId: null,
    };
    expect(teamLeader(group, [member, lead])?.id).toBe("lead");
    expect(teamLeader({ ...group, leaderId: "member" }, [member, lead])?.id).toBe("member");
  });

  it("summarizes team status", () => {
    expect(teamStatus([agent("a", "A", "A", "completed"), agent("b", "B", "B", "planning")])).toBe(
      "running",
    );
    expect(teamStatus([agent("a", "A", "A", "completed")])).toBe("completed");
    expect(pipelineState("waiting")).toBe("pending");
  });
});
