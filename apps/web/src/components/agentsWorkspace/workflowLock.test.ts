import { describe, expect, it } from "vite-plus/test";

import { startAgents } from "./orchestration";
import type { AgentStatus, AgentsWorkspaceState, WorkspaceTask } from "./types";
import { seedWorkspace } from "./workspaceData";
import {
  addWorkflowEdgeToState,
  removeWorkflowEdgeFromState,
  updateWorkflowEdgeInState,
} from "./workflowEdits";
import {
  isTeamWorking,
  teamWorkflowLockReason,
  teamWorkflowLockReasonForGroup,
} from "./workflowLock";

const member = (id: string, status: AgentStatus) => ({ id, status });
const task = (agentId: string, status: WorkspaceTask["status"]) => ({ agentId, status });

describe("teamWorkflowLockReason", () => {
  it.each(["running", "planning", "waiting", "blocked"] as const)(
    "locks while a member is %s",
    (status) => {
      expect(teamWorkflowLockReason([member("a", status)], [])).not.toBeNull();
    },
  );

  it.each(["queued", "running"] as const)("locks while a task is %s", (status) => {
    expect(teamWorkflowLockReason([member("a", "idle")], [task("a", status)])).not.toBeNull();
  });

  it.each(["completed", "failed", "idle", "paused"] as const)(
    "allows a team whose members are %s",
    (status) => {
      expect(
        teamWorkflowLockReason(
          [member("a", status)],
          [task("a", "completed"), task("a", "failed")],
        ),
      ).toBeNull();
    },
  );

  it("allows an empty team", () => {
    expect(isTeamWorking([], [])).toBe(false);
    expect(teamWorkflowLockReason([], [])).toBeNull();
  });

  it("ignores tasks that belong to another team", () => {
    expect(teamWorkflowLockReason([member("a", "idle")], [task("other", "running")])).toBeNull();
  });

  it("locks a paused team that still has a queued task", () => {
    expect(teamWorkflowLockReason([member("a", "paused")], [task("a", "queued")])).not.toBeNull();
  });

  it("locks while a member's live session runs, even when its status says idle", () => {
    const reason = teamWorkflowLockReason(
      [{ id: "a", status: "idle", name: "Alex" }],
      [],
      [{ agentId: "a", status: "running" }],
    );
    expect(reason).toContain("Alex is working");
  });

  it("names every member still working", () => {
    const reason = teamWorkflowLockReason(
      [
        { id: "a", status: "running", name: "Alex" },
        { id: "b", status: "idle", name: "Bao" },
      ],
      [],
      [{ agentId: "b", status: "running" }],
      "en",
    );
    expect(reason).toContain("Alex and Bao are working");
  });

  it("joins the names in the UI's language", () => {
    const members = [
      { id: "a", status: "running" as const, name: "Alex" },
      { id: "b", status: "running" as const, name: "Bao" },
      { id: "c", status: "running" as const, name: "Cy" },
    ];
    expect(teamWorkflowLockReason(members, [], [], "en")).toContain(
      "Alex, Bao, and Cy are working",
    );
    expect(teamWorkflowLockReason(members, [], [], "de")).toContain("Alex, Bao und Cy");
  });

  it("does not lock for a live request that is only waiting for Continue", () => {
    expect(
      teamWorkflowLockReason(
        [{ id: "a", status: "idle" }],
        [],
        [
          {
            agentId: "a",
            status: "running",
            interrupted: { status: "interrupted", workSoFar: "" },
          },
        ],
      ),
    ).toBeNull();
  });
});

describe("team workflow mutations", () => {
  const workspace = () => seedWorkspace("project", "/workspace");
  const finished = (state: AgentsWorkspaceState): AgentsWorkspaceState => ({
    ...state,
    agents: state.agents.map((agent) => ({
      ...agent,
      status: "completed" as const,
      progress: 100,
    })),
    tasks: state.tasks.map((task) => ({ ...task, status: "completed" as const })),
  });

  it("uses the team's own members and tasks for the lock", () => {
    const state = workspace();
    const groupId = state.groups[0]!.id;
    expect(teamWorkflowLockReasonForGroup(state, groupId)).toBeNull();

    const running = startAgents(state, [state.agents[0]!.id]);
    expect(teamWorkflowLockReasonForGroup(running, groupId)).not.toBeNull();
  });

  it("adds a link once the work has finished", () => {
    const state = finished(workspace());
    const [source, target] = state.agents;
    const next = addWorkflowEdgeToState(state, {
      source: source!.id,
      target: target!.id,
      kind: "communication",
      condition: "always",
    });
    expect(next.edges).toHaveLength(state.edges.length + 1);
  });

  it("refuses a link from a designer that was opened before the run", () => {
    const state = workspace();
    const running = startAgents(state, [state.agents[0]!.id]);
    const [source, target] = running.agents;
    const next = addWorkflowEdgeToState(running, {
      source: source!.id,
      target: target!.id,
      kind: "communication",
      condition: "always",
    });
    expect(next).toBe(running);
  });

  it("refuses removing a link while the team works", () => {
    const state = workspace();
    const running = startAgents(state, [state.agents[0]!.id]);
    const edge = running.edges[0]!;
    expect(removeWorkflowEdgeFromState(running, edge.id)).toBe(running);
  });

  it("refuses changing a link while the team works", () => {
    const state = workspace();
    const running = startAgents(state, [state.agents[0]!.id]);
    const edge = running.edges[0]!;
    expect(updateWorkflowEdgeInState(running, edge.id, { maxLoops: 2 })).toBe(running);
  });

  it("removes a link once the work has finished", () => {
    const state = finished(workspace());
    const edge = state.edges[0]!;
    const next = removeWorkflowEdgeFromState(state, edge.id);
    expect(next.edges.some((candidate) => candidate.id === edge.id)).toBe(false);
  });
});
