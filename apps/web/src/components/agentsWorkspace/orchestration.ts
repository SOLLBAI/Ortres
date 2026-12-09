/* oxlint-disable t3code/no-untranslated-copy -- Orchestration events and role templates are user data, not static UI chrome. */
import { type AgentsWorkspaceState, type WorkspaceAgent, type WorkspaceTask } from "./types";
import { isAgentInDeletedGroup } from "./teamDeletion";
import { newId, nowIso } from "./workspaceData";

export interface WorkspaceStats {
  readonly total: number;
  readonly running: number;
  readonly waiting: number;
  readonly blocked: number;
  readonly completed: number;
  readonly failed: number;
  readonly activeTasks: number;
  readonly progress: number;
}

export function workspaceStats(state: AgentsWorkspaceState): WorkspaceStats {
  const agents = state.agents.filter((agent) => !isAgentInDeletedGroup(state, agent));
  const agentIds = new Set(agents.map((agent) => agent.id));
  const progress =
    agents.length === 0
      ? 0
      : Math.round(agents.reduce((sum, agent) => sum + agent.progress, 0) / agents.length);
  return {
    total: agents.length,
    running: agents.filter((agent) => agent.status === "running" || agent.status === "planning")
      .length,
    waiting: agents.filter((agent) => agent.status === "waiting").length,
    blocked: agents.filter((agent) => agent.status === "blocked").length,
    completed: agents.filter((agent) => agent.status === "completed").length,
    failed: agents.filter((agent) => agent.status === "failed").length,
    activeTasks: state.tasks.filter(
      (task) =>
        agentIds.has(task.agentId) && (task.status === "queued" || task.status === "running"),
    ).length,
    progress,
  };
}

function dependenciesOf(state: AgentsWorkspaceState, agentId: string): WorkspaceAgent[] {
  const sourceIds = state.edges
    .filter((edge) => edge.target === agentId && edge.kind === "dependency")
    .map((edge) => edge.source);
  return state.agents.filter(
    (agent) => sourceIds.includes(agent.id) && !isAgentInDeletedGroup(state, agent),
  );
}

export function startAgents(
  state: AgentsWorkspaceState,
  agentIds: ReadonlyArray<string>,
): AgentsWorkspaceState {
  const targets = new Set(agentIds);
  const events = [...state.events];
  const tasks = [...state.tasks];
  const agents = state.agents.map((agent) => {
    if (!targets.has(agent.id) || isAgentInDeletedGroup(state, agent)) return agent;
    const deps = dependenciesOf(state, agent.id);
    const failedDep = deps.find((dep) => dep.status === "failed");
    const incomplete = deps.find((dep) => dep.status !== "completed" && dep.status !== "failed");
    const status: WorkspaceAgent["status"] = failedDep
      ? "blocked"
      : incomplete
        ? "waiting"
        : "running";
    events.push({
      id: newId(),
      at: nowIso(),
      agentId: agent.id,
      text: `${agent.name} ${status === "waiting" ? "is waiting for dependencies" : "started"}.`,
      tone: status === "blocked" ? "error" : "info",
    });
    if (!tasks.some((task) => task.agentId === agent.id && task.status === "running")) {
      tasks.push({
        id: newId(),
        agentId: agent.id,
        title: agent.currentTask === "No active task" ? "Execute assigned work" : agent.currentTask,
        status: status === "running" ? "running" : "queued",
        progress: agent.progress,
        startedAt: nowIso(),
        finishedAt: null,
        result: "",
      });
    }
    return { ...agent, status, progress: agent.progress };
  });
  return { ...state, agents, tasks, events: events.slice(-200), updatedAt: nowIso() };
}

function tickAgent(
  agent: WorkspaceAgent,
  dependencies: ReadonlyArray<WorkspaceAgent>,
): { agent: WorkspaceAgent; completed: boolean; blocked: boolean; started: boolean } {
  if (agent.status === "completed" || agent.status === "failed" || agent.status === "idle") {
    return { agent, completed: false, blocked: false, started: false };
  }
  if (agent.status === "paused") {
    return { agent, completed: false, blocked: false, started: false };
  }
  if (agent.status === "waiting" || agent.status === "blocked") {
    if (dependencies.some((dep) => dep.status === "failed")) {
      return {
        agent: { ...agent, status: "blocked" },
        completed: false,
        blocked: agent.status !== "blocked",
        started: false,
      };
    }
    const ready = dependencies.every((dep) => dep.status === "completed");
    if (!ready) return { agent, completed: false, blocked: false, started: false };
    return {
      agent: { ...agent, status: "running" },
      completed: false,
      blocked: false,
      started: true,
    };
  }
  if (agent.status !== "running" && agent.status !== "planning") {
    return { agent, completed: false, blocked: false, started: false };
  }
  const delta = 5 + Math.floor(Math.random() * 9);
  const progress = Math.min(100, agent.progress + delta);
  if (progress >= 100) {
    return {
      agent: { ...agent, progress: 100, status: "completed" },
      completed: true,
      blocked: false,
      started: false,
    };
  }
  return {
    agent: { ...agent, progress, status: "running" },
    completed: false,
    blocked: false,
    started: false,
  };
}

/** A team task is handed out, queued, or planned by a manager; only a real reply settles it. */
function isTeamTask(task: WorkspaceTask): boolean {
  return (
    task.queue !== undefined ||
    task.assignedBy !== undefined ||
    task.parentTaskId !== undefined ||
    task.supersedes !== undefined ||
    task.dependsOn !== undefined ||
    task.expectedOutput !== undefined ||
    task.parentTodoId !== undefined
  );
}

export function orchestrationTick(state: AgentsWorkspaceState): AgentsWorkspaceState {
  const events = [...state.events];
  let changed = false;
  const completedAgents: string[] = [];
  const startedAgents: string[] = [];
  // An agent working a request in a real harness session is settled by that session, not here.
  const sessionDriven = new Set(
    (state.groupRequests ?? [])
      .filter((request) => request.status === "running" && request.threadId !== undefined)
      .map((request) => request.agentId),
  );
  const agents = state.agents.map((agent) => {
    // A standalone agent works only in its own harness session; never simulate its progress.
    if (
      agent.groupId === null ||
      isAgentInDeletedGroup(state, agent) ||
      sessionDriven.has(agent.id)
    ) {
      return agent;
    }
    const result = tickAgent(agent, dependenciesOf(state, agent.id));
    if (result.agent !== agent) changed = true;
    if (result.completed) completedAgents.push(agent.id);
    if (result.started) startedAgents.push(agent.id);
    return result.agent;
  });
  const tasks = state.tasks.map((task) => {
    const agent = agents.find((candidate) => candidate.id === task.agentId);
    // A handed-out or queued task runs in a member's session, which settles it; the agent's status
    // from an earlier or later run must not move it.
    if (
      agent === undefined ||
      isAgentInDeletedGroup(state, agent) ||
      sessionDriven.has(agent.id) ||
      isTeamTask(task) ||
      (task.status !== "running" && task.status !== "queued")
    ) {
      return task;
    }
    const nextStatus: WorkspaceTask["status"] =
      agent.status === "completed"
        ? "completed"
        : agent.status === "running"
          ? "running"
          : agent.status === "blocked" || agent.status === "failed"
            ? "failed"
            : task.status;
    if (nextStatus === task.status && agent.progress === task.progress) return task;
    changed = true;
    return {
      ...task,
      status: nextStatus,
      progress: agent.progress,
      ...(nextStatus === "completed" || nextStatus === "failed"
        ? {
            finishedAt: nowIso(),
            result: nextStatus === "completed" ? "Work completed." : "Blocked.",
          }
        : {}),
    };
  });
  for (const id of completedAgents) {
    const agent = agents.find((candidate) => candidate.id === id);
    if (agent) {
      changed = true;
      events.push({
        id: newId(),
        at: nowIso(),
        agentId: id,
        text: `${agent.name} completed its task.`,
        tone: "success",
      });
    }
  }
  for (const id of startedAgents) {
    const agent = agents.find((candidate) => candidate.id === id);
    if (agent) {
      changed = true;
      events.push({
        id: newId(),
        at: nowIso(),
        agentId: id,
        text: `${agent.name} unblocked and started.`,
        tone: "info",
      });
    }
  }
  // Nothing actually moved (often a member is mid-run in a session the server settles), so keep
  // the same object: a fresh one every 550 ms re-rendered the workspace and reset the save timer.
  if (!changed) return state;
  return { ...state, agents, tasks, events: events.slice(-200), updatedAt: nowIso() };
}

export function hasActiveAgents(state: AgentsWorkspaceState): boolean {
  return state.agents.some(
    (agent) =>
      !isAgentInDeletedGroup(state, agent) &&
      ["running", "planning", "waiting", "blocked"].includes(agent.status),
  );
}

/**
 * Whether the orchestration tick can move anything: an agent it simulates (a team member that is
 * not working in a real session) or a simulated request it settles. Session-driven work is settled
 * by its session, so a team working only in sessions needs no tick.
 */
export function hasSimulatedWork(state: AgentsWorkspaceState): boolean {
  const requests = state.groupRequests ?? [];
  const sessionDriven = new Set(
    requests
      .filter((request) => request.status === "running" && request.threadId !== undefined)
      .map((request) => request.agentId),
  );
  if (requests.some((request) => request.status === "running" && request.threadId === undefined)) {
    return true;
  }
  return state.agents.some(
    (agent) =>
      agent.groupId !== null &&
      !sessionDriven.has(agent.id) &&
      !isAgentInDeletedGroup(state, agent) &&
      ["running", "planning", "waiting", "blocked"].includes(agent.status),
  );
}

export function pauseAgents(state: AgentsWorkspaceState): AgentsWorkspaceState {
  return {
    ...state,
    agents: state.agents.map((agent) =>
      !isAgentInDeletedGroup(state, agent) &&
      (agent.status === "running" || agent.status === "planning" || agent.status === "waiting")
        ? { ...agent, status: "paused" }
        : agent,
    ),
    updatedAt: nowIso(),
  };
}

export function resumeAgents(state: AgentsWorkspaceState): AgentsWorkspaceState {
  return {
    ...state,
    agents: state.agents.map((agent) =>
      !isAgentInDeletedGroup(state, agent) && agent.status === "paused"
        ? { ...agent, status: "running" }
        : agent,
    ),
    updatedAt: nowIso(),
  };
}

export function resetAgents(state: AgentsWorkspaceState): AgentsWorkspaceState {
  const activeIds = new Set(
    state.agents.filter((agent) => !isAgentInDeletedGroup(state, agent)).map((agent) => agent.id),
  );
  return {
    ...state,
    agents: state.agents.map((agent) =>
      activeIds.has(agent.id)
        ? {
            ...agent,
            status: "idle",
            progress: 0,
            currentTask:
              agent.currentTask === "No active task" ? "Awaiting assignment" : agent.currentTask,
            artifacts: [],
          }
        : agent,
    ),
    tasks: state.tasks.filter((task) => !activeIds.has(task.agentId)),
    updatedAt: nowIso(),
  };
}
