import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";

/**
 * Narrows the workspace canvas to the conversation the Workflow tab is showing. Teams keep their
 * own members, group frame and internal edges; an agent keeps itself and its descendants.
 */
export function scopeWorkflowToConversation(
  state: AgentsWorkspaceState,
  conversation: {
    readonly group: WorkspaceGroup | null;
    readonly agent: WorkspaceAgent | null;
    readonly members: ReadonlyArray<WorkspaceAgent>;
  },
): AgentsWorkspaceState {
  const { group, agent, members } = conversation;
  if (group !== null) {
    const ids = new Set(members.map((member) => member.id));
    return {
      ...state,
      agents: state.agents.filter((candidate) => ids.has(candidate.id)),
      groups: state.groups.filter((candidate) => candidate.id === group.id),
      edges: state.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target)),
      tasks: state.tasks.filter((task) => ids.has(task.agentId)),
      events: state.events.filter((event) => event.agentId === null || ids.has(event.agentId)),
    };
  }
  if (agent !== null) {
    const ids = new Set([agent.id]);
    let grew = true;
    while (grew) {
      grew = false;
      for (const candidate of state.agents) {
        if (candidate.parentId !== null && ids.has(candidate.parentId) && !ids.has(candidate.id)) {
          ids.add(candidate.id);
          grew = true;
        }
      }
    }
    return {
      ...state,
      agents: state.agents.filter((candidate) => ids.has(candidate.id)),
      groups: [],
      edges: state.edges.filter((edge) => ids.has(edge.source) && ids.has(edge.target)),
      tasks: state.tasks.filter((task) => ids.has(task.agentId)),
      events: state.events.filter((event) => event.agentId === null || ids.has(event.agentId)),
    };
  }
  return state;
}
