/**
 * Moves one team, with its members and everything that belongs to them, from one project's
 * workspace document to another's. A team keeps going when the user points it at another project;
 * only the folder it works in changes. Documents stay opaque records here, as in the service.
 */
type Doc = Record<string, unknown>;
type Item = Record<string, unknown>;

export type TeamMoveFailure = "missing-team" | "team-running";

const list = (doc: Doc, key: string): ReadonlyArray<Item> => {
  const value = doc[key];
  return Array.isArray(value) ? value.filter((item): item is Item => isRecord(item)) : [];
};

function isRecord(value: unknown): value is Item {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

const idOf = (item: Item): string | null => (typeof item.id === "string" ? item.id : null);

const strings = (value: unknown): ReadonlyArray<string> =>
  Array.isArray(value) ? value.filter((entry): entry is string => typeof entry === "string") : [];

/**
 * A moved member has no session in the new project yet: its old thread, worktree and roster
 * key point at the old folder. The old thread is kept as a past session, so it can be archived.
 */
function movedAgent(agent: Item, now: string): Item {
  const {
    threadId,
    sessionRosterKey: _rosterKey,
    keptWorktree: _keptWorktree,
    worktreeRemoved: _worktreeRemoved,
    worktree: _worktree,
    ...rest
  } = agent;
  const past = Array.isArray(agent.pastSessions) ? agent.pastSessions : [];
  const busy = agent.status === "running" || agent.status === "planning";
  return {
    ...rest,
    // Its configured checkout pointed at the old project's folder; the next session
    // starts in the new project's default checkout instead.
    worktree: "",
    ...(busy ? { status: "idle", progress: 0, currentTask: "" } : {}),
    ...(typeof threadId === "string"
      ? {
          pastSessions: [
            ...past,
            { threadId, task: "Worked in the previous project", endedAt: now },
          ],
        }
      : {}),
  };
}

export function moveTeamBetweenDocuments(input: {
  readonly from: Doc;
  readonly to: Doc | null;
  readonly groupId: string;
  readonly toProjectId: string;
  readonly now: string;
}): { readonly from: Doc; readonly to: Doc } | { readonly failure: TeamMoveFailure } {
  const { from, groupId, now } = input;
  const group = list(from, "groups").find((item) => idOf(item) === groupId);
  if (group === undefined) return { failure: "missing-team" };
  const running = list(from, "groupRequests").some(
    (request) => request.groupId === groupId && request.status === "running",
  );
  if (running) return { failure: "team-running" };

  const agentIds = new Set(
    list(from, "agents").flatMap((agent) => {
      const id = idOf(agent);
      return id !== null && agent.groupId === groupId ? [id] : [];
    }),
  );
  const owners = new Set([groupId, ...agentIds]);
  const isEdgeOfTeam = (edge: Item) =>
    agentIds.has(String(edge.source)) || agentIds.has(String(edge.target));
  const isTaskOfTeam = (task: Item) =>
    agentIds.has(String(task.agentId)) ||
    (isRecord(task.queued) && task.queued.groupId === groupId);
  const isEventOfTeam = (event: Item) =>
    event.groupId === groupId || agentIds.has(String(event.agentId));

  const split = (key: string, belongs: (item: Item) => boolean) => {
    const items = list(from, key);
    return {
      moved: items.filter(belongs),
      kept: items.filter((item) => !belongs(item)),
    };
  };
  const groups = split("groups", (item) => idOf(item) === groupId);
  const agents = split("agents", (item) => agentIds.has(idOf(item) ?? ""));
  const edges = split("edges", isEdgeOfTeam);
  const tasks = split("tasks", isTaskOfTeam);
  const proposals = split("proposals", (item) => agentIds.has(String(item.createdBy)));
  const requests = split("groupRequests", (item) => item.groupId === groupId);
  const events = split("events", isEventOfTeam);

  const fromMessages = isRecord(from.messages) ? from.messages : {};
  const movedMessages: Item = {};
  const keptMessages: Item = {};
  for (const [conversationId, value] of Object.entries(fromMessages)) {
    if (owners.has(conversationId)) movedMessages[conversationId] = value;
    else keptMessages[conversationId] = value;
  }

  const ids = (items: ReadonlyArray<Item>) => items.flatMap((item) => idOf(item) ?? []);
  const movedIds = {
    groups: ids(groups.moved),
    agents: ids(agents.moved),
    edges: ids(edges.moved),
    proposals: ids(proposals.moved),
  };
  const tombstonesOf = (doc: Doc): Item => (isRecord(doc.tombstones) ? doc.tombstones : {});

  // A tab still showing the old project saves its copy back; tombstones keep it from bringing
  // the team back there.
  const fromTombstones = tombstonesOf(from);
  const nextFrom: Doc = {
    ...from,
    groups: groups.kept,
    agents: agents.kept,
    edges: edges.kept,
    tasks: tasks.kept,
    proposals: proposals.kept,
    groupRequests: requests.kept,
    events: events.kept,
    messages: keptMessages,
    tombstones: Object.fromEntries(
      (["groups", "agents", "edges", "proposals"] as const).map((key) => [
        key,
        [...new Set([...strings(fromTombstones[key]), ...movedIds[key]])],
      ]),
    ),
    updatedAt: now,
  };

  const to: Doc = input.to ?? {
    version: 1,
    projectId: input.toProjectId,
    agents: [],
    edges: [],
    groups: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: now,
  };
  const toTombstones = tombstonesOf(to);
  const withoutMoved = (key: string, moved: ReadonlyArray<Item>) => {
    const movedSet = new Set(ids(moved));
    return [...list(to, key).filter((item) => !movedSet.has(idOf(item) ?? "")), ...moved];
  };
  const toMessages = isRecord(to.messages) ? to.messages : {};
  const nextTo: Doc = {
    ...to,
    projectId: input.toProjectId,
    groups: withoutMoved("groups", groups.moved),
    agents: withoutMoved(
      "agents",
      agents.moved.map((agent) => movedAgent(agent, now)),
    ),
    edges: withoutMoved("edges", edges.moved),
    tasks: withoutMoved("tasks", tasks.moved),
    proposals: withoutMoved("proposals", proposals.moved),
    groupRequests: withoutMoved("groupRequests", requests.moved),
    events: withoutMoved("events", events.moved),
    messages: { ...toMessages, ...movedMessages },
    // The team may have lived here before and been moved away; it is welcome back.
    tombstones: Object.fromEntries(
      (["groups", "agents", "edges", "proposals"] as const).map((key) => {
        const back = new Set(movedIds[key]);
        return [key, strings(toTombstones[key]).filter((id) => !back.has(id))];
      }),
    ),
    updatedAt: now,
  };
  return { from: nextFrom, to: nextTo };
}

/** The live teams of one project's workspace, for the sidebar's list of every project's teams. */
export function teamSummaries<P extends string>(
  doc: Doc,
  projectId: P,
): ReadonlyArray<{
  readonly projectId: P;
  readonly groupId: string;
  readonly name: string;
  readonly color?: string;
  readonly avatar?: string;
  readonly memberCount: number;
}> {
  const agents = list(doc, "agents");
  return list(doc, "groups").flatMap((group) => {
    const id = idOf(group);
    if (id === null || typeof group.name !== "string") return [];
    if (group.deletedAt !== undefined && group.deletedAt !== null) return [];
    return [
      {
        projectId,
        groupId: id,
        name: group.name,
        ...(typeof group.color === "string" ? { color: group.color } : {}),
        ...(typeof group.avatar === "string" ? { avatar: group.avatar } : {}),
        memberCount: agents.filter((agent) => agent.groupId === id).length,
      },
    ];
  });
}
