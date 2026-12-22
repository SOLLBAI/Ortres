// The operations record.mts runs, each scenario on its own database.
type Any = any;

const at = (second: number) => new Date(Date.UTC(2026, 3, 30, 12, 0, second)).toISOString();

const NAMED: Record<string, Any> = {
  threadId: "thread:1",
  appThreadId: "thread:1",
  runId: "run:1",
  nodeId: "node:1",
  rootNodeId: "node:1",
  projectId: "project:1",
  providerInstanceId: "codex",
  instanceId: "codex",
  driver: "codex",
  model: "gpt-5",
  aggregateId: "project:1",
};

export const makeScenarios = ({
  contracts,
  effectRequests,
  sampler,
}: Any): Record<string, Array<Any>> => {
  let ids = 0;
  const event = (type: string, payload: Any, extra: Any = {}): Any => ({
    id: `event:${++ids}`,
    type,
    threadId: payload.threadId ?? payload.appThreadId ?? "thread:1",
    occurredAt: at(ids),
    payload,
    ...extra,
  });
  const write = (...events: Array<Any>) => ({ op: "write", input: { events } });
  const effect = (id: string, request: Any, extra: Any = {}): Any => ({
    id,
    commandId: "command:effects",
    threadId: "thread:1",
    request,
    ...extra,
  });

  const sample = sampler(NAMED);
  const members = contracts.OrchestrationV2DomainEventJson.members.map((member: Any) => {
    const literal = member.fields.type.ast;
    const types: Array<string> =
      literal._tag === "Union" ? literal.types.map((one: Any) => one.literal) : [literal.literal];
    return { types, payloads: sample(member.fields.payload) as Array<Any> };
  });
  const payloads = (type: string): Array<Any> =>
    members.find(({ types }: Any) => types.includes(type)).payloads;
  const smallest = (type: string, over: Any = {}): Any => ({ ...payloads(type).at(-1), ...over });

  const thread = (id: string, over: Any = {}) => ({
    ...smallest("thread.created"),
    id,
    title: `Thread ${id}`,
    lineage: { rootThreadId: id, parentThreadId: null, relationshipToParent: null },
    forkedFrom: null,
    activeProviderThreadId: null,
    archivedAt: null,
    deletedAt: null,
    ...over,
  });
  const created = (id: string, over: Any = {}) =>
    event("thread.created", thread(id, over), { threadId: id });
  const run = (id: string, over: Any = {}) =>
    smallest("run.created", { id, ordinal: 1, status: "running", activeAttemptId: null, ...over });
  const message = (id: string, over: Any = {}) =>
    smallest("message.updated", {
      id,
      role: "assistant",
      streaming: false,
      text: "hello",
      ...over,
    });
  const item = (id: string, over: Any) => ({
    id,
    threadId: "thread:1",
    runId: "run:1",
    nodeId: "node:1",
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 5,
    status: "completed",
    title: null,
    startedAt: null,
    completedAt: null,
    updatedAt: at(0),
    ...over,
  });

  // Every event type with every payload variant. Odd variants write to the row of the one before.
  // One database per kind of row keeps the comparison after each operation small.
  const everyEvent: Record<string, Array<Any>> = {};
  for (const { types, payloads: values } of members) {
    const isThread = types[0].startsWith("thread.");
    types.forEach((type: string, typeIndex: number) => {
      values.forEach((value: Any, index: number) => {
        const isEnd = index === 0 || index === values.length - 1;
        if (types.length > 2 && !isEnd && index % types.length !== typeIndex) return;
        const entity = type.split(".")[0]!;
        const scenario = isThread && types.length > 2 ? `every ${type}` : `every ${entity}`;
        everyEvent[scenario] ??= [write(created("thread:1"))];
        const id = `${entity}:v${index >> 1}`;
        const hasId = "id" in value;
        // Tables that hold one row per ordinal need another ordinal for another row.
        const ordinal = ["ordinal", "attemptOrdinal", "ordinalWithinScope"].find(
          (key) => key in value && type !== "turn-item.updated",
        );
        const payload = {
          ...value,
          ...(hasId ? { id } : {}),
          ...(ordinal === undefined ? {} : { [ordinal]: (index >> 1) + 1 }),
        };
        const extra: Any =
          index % 3 === 0
            ? {
                runId: "run:1",
                nodeId: "node:1",
                driver: "codex",
                providerInstanceId: "codex",
                rawEventId: "raw:1",
              }
            : {};
        if (isThread && hasId) extra.threadId = id;
        everyEvent[scenario]!.push({
          ...write(event(type, payload, extra)),
          // Node binds this optional id without a fallback, which SQLite refuses.
          ...(type === "turn-item.updated" &&
          payload.type === "fork" &&
          payload.providerThreadId === undefined
            ? { fails: true }
            : {}),
        });
      });
    });
  }

  const search = [
    write(created("thread:1")),
    write(event("message.updated", message("message:1", { text: "Streaming…", streaming: true }))),
    write(event("message.updated", message("message:1", { text: "It’s the ‘final’ café answer" }))),
    write(
      event("message.updated", message("message:1", { text: "edited [link](https://a.test)" })),
    ),
    write(
      event("message.updated", message("message:2", { role: "user", text: "Ultrathink:\t find" })),
    ),
    write(
      event(
        "message.updated",
        message("message:3", {
          role: "user",
          text: "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]",
        }),
      ),
    ),
    write(event("message.updated", message("message:2", { role: "system", text: "gone" }))),
    write(event("message.updated", message("message:4", { text: "Tiếng Việt 日本語 😀 ab" }))),
    write(event("message.updated", message("message:1", { text: "back", streaming: true }))),
    write(
      created("thread:child", {
        lineage: {
          rootThreadId: "thread:1",
          parentThreadId: "thread:1",
          relationshipToParent: "subagent",
        },
      }),
    ),
    write(
      event("message.updated", message("message:5", { threadId: "thread:child", text: "hidden" })),
    ),
  ];

  const runLifecycle = [
    write(created("thread:1")),
    write(event("run.created", run("run:1", { status: "running" }))),
    write(
      event("run.background-work-cancelled", {
        ...payloads("run.background-work-cancelled")[0],
        runId: "run:1",
      }),
      event("run.output-submitted", { ...payloads("run.output-submitted")[0], runId: "run:1" }),
    ),
    write(event("run.updated", run("run:1", { status: "completed", completedAt: at(9) }))),
    write(
      event("run.updated", {
        ...payloads("run.updated")[0],
        id: "run:1",
        delegatedCompletion: payloads("run.updated")[0].delegatedCompletion,
      }),
    ),
    write(event("run.updated", run("run:1", { status: "failed" }))),
    // A row whose thread does not match stays as it was.
    write(
      event(
        "run.output-submitted",
        { ...payloads("run.output-submitted")[0], runId: "run:1" },
        { threadId: "thread:other" },
      ),
    ),
    {
      op: "writeWithEffects",
      input: {
        updateDelegatedCompletionOnly: true,
        commandId: "command:cohort",
        events: [
          event("run.updated", {
            ...payloads("run.updated")[0],
            id: "run:1",
            status: "cancelled",
          }),
          event("run.updated", { ...payloads("run.updated")[0], id: "run:missing" }),
        ],
        effects: [effect("effect:start", { type: "provider-turn.start", runId: "run:1" })],
      },
    },
    write(event("subagent.updated", { ...payloads("subagent.updated")[0], id: "node:sub" })),
    write(event("subagent.updated", smallest("subagent.updated", { id: "node:sub" }))),
    // The event log stores a repeated prompt once.
    write(
      event("subagent.updated", smallest("subagent.updated", { id: "node:sub2", prompt: "Do it" })),
      event("subagent.updated", smallest("subagent.updated", { id: "node:sub2", prompt: "Do it" })),
    ),
    write(
      event("subagent.updated", smallest("subagent.updated", { id: "node:sub2", prompt: "More" })),
    ),
    write(
      event("subagent.updated", smallest("subagent.updated", { id: "node:sub2", prompt: "More" })),
    ),
  ];

  const providerRows = [
    write(created("thread:1")),
    write(
      event(
        "provider-thread.updated",
        {
          ...payloads("provider-thread.updated")[0],
          id: "provider-thread:1",
        },
        { runId: "run:7" },
      ),
    ),
    write(
      event(
        "provider-thread.updated",
        {
          ...payloads("provider-thread.updated")[0],
          id: "provider-thread:1",
          pendingBackgroundTasks: (
            payloads("provider-thread.updated")[0].pendingBackgroundTasks ?? []
          ).map(({ runId: _, ...task }: Any) => task),
        },
        { runId: "run:8" },
      ),
    ),
    write(event("thread.metadata-updated", thread("thread:1", { title: "Renamed" }))),
    write(
      event("provider-turn.updated", {
        ...payloads("provider-turn.updated")[0],
        id: "provider-turn:1",
      }),
    ),
    write(
      event("provider-turn.updated", smallest("provider-turn.updated", { id: "provider-turn:1" })),
    ),
    write(
      event("provider-session.attached", {
        ...payloads("provider-session.attached")[0],
        id: "ps:1",
      }),
    ),
    write(
      event("provider-session.attached", {
        ...payloads("provider-session.attached")[0],
        id: "ps:1",
      }),
    ),
    write(
      event(
        "provider-session.detached",
        smallest("provider-session.detached", { providerSessionId: "ps:1" }),
      ),
    ),
  ];

  const link = (over: Any) => ({ ...payloads("thread.pull-request-link-updated").at(-1), ...over });
  const pull = (url: string, repository: string, number: number, over: Any = {}) =>
    link({ url, repository, number, ...over });
  const threadRows = [
    write(created("thread:1")),
    write(
      event(
        "thread.pull-request-link-updated",
        pull("https://github.com/Acme/Site/pull/12", "acme/site", 12),
      ),
    ),
    write(
      event(
        "thread.pull-request-link-updated",
        pull("https://github.com/acme/site/pull/12/files", "acme/site", 12),
      ),
    ),
    write(
      event(
        "thread.pull-request-link-updated",
        pull("https://gitlab.com/group/sub/app/-/merge_requests/7", "group/sub/app", 7),
      ),
    ),
    write(
      event(
        "thread.pull-request-link-updated",
        pull("https://git.example.test/o/r/pulls/3", "o/r", 3),
      ),
    ),
    write(
      event("thread.pull-request-link-updated", payloads("thread.pull-request-link-updated")[0]),
    ),
    write(event("thread.visit-recorded", payloads("thread.visit-recorded")[0])),
    write(event("thread.visit-recorded", { lastVisitedAt: at(50) })),
    write(event("thread.visit-recorded", { lastVisitedAt: null, opens: [] })),
    write(event("thread.deleted", thread("thread:1", { deletedAt: at(60) }))),
    {
      ...write(
        event("thread.visit-recorded", { lastVisitedAt: at(1) }, { threadId: "thread:none" }),
      ),
      fails: true,
    },
    {
      ...write(
        event("message.updated", message("message:rolled-back")),
        event("thread.pull-request-link-updated", pull("https://github.com/a/b/pull/1", "a/b", 1), {
          threadId: "thread:none",
        }),
      ),
      fails: true,
    },
    // The sequence numbers of a rolled back write are used again.
    write(event("message.updated", message("message:after"))),
    write(),
  ];
  const repeated = event("message.updated", message("message:repeated"));
  threadRows.push(write(repeated), { ...write(repeated), fails: true });

  const numbers = [1e21, 1.5e-7, 0.1, 123456789012345680000, -0.5, 5e-324, 1.7976931348623157e308];
  const positions = [
    write(created("thread:1")),
    write(event("run.created", run("run:1", { ordinal: 1 }))),
    write(
      event("turn-item.updated", item("item:1", { type: "reasoning", text: "a", streaming: true })),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:2", { type: "reasoning", text: "b", streaming: false }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:1", { type: "reasoning", text: "ab", streaming: false }),
      ),
    ),
    // The run's own event in the same write names its ordinal before its row exists.
    write(
      event(
        "turn-item.updated",
        item("item:3", { type: "reasoning", text: "c", streaming: false, runId: "run:2" }),
      ),
      event("run.created", run("run:2", { ordinal: 2 })),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:2", {
          type: "reasoning",
          text: "b",
          streaming: false,
          runId: "run:2",
          status: "pending",
        }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:2", { type: "reasoning", text: "b", streaming: false, runId: "run:2" }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:4", { type: "reasoning", text: "d", streaming: false, runId: null }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:5", { type: "reasoning", text: "e", streaming: false, runId: "run:unknown" }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:6", {
          type: "dynamic_tool",
          toolName: "numbers",
          input: { numbers, "10": 1, "9": 2, text: '\u0000\u001f\u2028\u007f"\\/' },
          output: "x".repeat(70_000),
        }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:7", {
          type: "dynamic_tool",
          toolName: "Task",
          input: {},
          output: { content: [{ type: "text", text: "inline" }], isError: false },
        }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:8", {
          type: "user_message",
          createdBy: "user",
          creationSource: "web",
          messageId: "message:1",
          inputIntent: "turn_start",
          text: "count me",
          attachments: [],
        }),
      ),
      event(
        "turn-item.updated",
        item("item:9", {
          type: "assistant_message",
          messageId: "message:2",
          text: "me too",
          streaming: false,
        }),
      ),
    ),
    write(
      event(
        "turn-item.updated",
        item("item:8", {
          type: "assistant_message",
          messageId: "message:1",
          text: "changed",
          streaming: false,
        }),
      ),
    ),
  ];

  const request = (over: Any) =>
    smallest("runtime-request.updated", {
      id: "request:1",
      nodeId: "node:question",
      providerTurnId: "provider-turn:1",
      kind: "user_input",
      status: "pending",
      responseCapability: { type: "live", providerSessionId: "ps:1" },
      resolvedAt: null,
      ...over,
    });
  const cancelEvents = (requestId: string) => [
    event("runtime-request.updated", request({ id: requestId, status: "cancelled" })),
    event("node.updated", smallest("node.updated", { id: "node:question", status: "cancelled" })),
    event(
      "turn-item.updated",
      item("item:question", {
        type: "user_input_request",
        requestId,
        questions: [],
        status: "cancelled",
      }),
    ),
    event("message.updated", message("message:kept")),
  ];
  const runCurrent = (over: Any) => ({
    op: "writeIfRunCurrent",
    input: {
      threadId: "thread:1",
      runId: "run:1",
      activeAttemptId: "attempt:1",
      expectedStatus: "running",
      events: [event("message.updated", message(`message:current:${ids}`))],
      ...over,
    },
  });
  const owner = (over: Any) => ({
    op: "writeIfProviderThreadOwner",
    input: {
      providerThreadId: "provider-thread:1",
      runId: "run:1",
      activeAttemptId: "attempt:1",
      expectedLastRunOrdinal: 1,
      events: [event("message.updated", message(`message:owner:${ids}`))],
      ...over,
    },
  });
  const providerThread = {
    ...payloads("provider-thread.updated")[0],
    id: "provider-thread:1",
    firstRunOrdinal: 1,
    lastRunOrdinal: 1,
    nativeThreadRef: { driver: "codex", nativeId: "native:1", strength: "strong" },
  };
  const storedItem = item("item:guarded", {
    type: "reasoning",
    text: "x",
    streaming: false,
    ordinal: 1_000_001,
  });
  const storedSubagent = smallest("subagent.updated", { id: "node:guarded" });
  const unchanged = (op: string, expected: Any) => ({
    op,
    input: { expected, events: [event("message.updated", message(`message:unchanged:${ids}`))] },
  });
  const imported = (over: Any) => ({
    op: "write",
    input: {
      unlessNativeThreadOwned: {
        driver: "codex",
        providerInstanceId: "codex",
        appThreadId: "thread:2",
        nativeThreadRef: { driver: "codex", nativeId: "native:1", strength: "strong" },
        ...over,
      },
      events: [event("message.updated", message(`message:imported:${ids}`))],
    },
  });
  const guards = [
    write(
      created("thread:1"),
      event("run.created", run("run:1", { activeAttemptId: "attempt:1" })),
    ),
    write(event("runtime-request.updated", request({}))),
    {
      op: "write",
      input: { guardPendingUserInputCancellations: true, events: cancelEvents("request:1") },
    },
    write(
      event(
        "runtime-request.updated",
        request({ id: "request:2", status: "resolved", resolvedAt: at(3) }),
      ),
    ),
    {
      op: "write",
      input: { guardPendingUserInputCancellations: true, events: cancelEvents("request:2") },
    },
    {
      op: "write",
      input: { guardPendingUserInputCancellations: true, events: cancelEvents("request:none") },
    },
    runCurrent({ commandId: "command:current", guardPendingUserInputCancellations: true }),
    runCurrent({ expectedStatus: "completed" }),
    runCurrent({ activeAttemptId: "attempt:2" }),
    runCurrent({ runId: "run:none" }),
    write(
      event(
        "turn-item.updated",
        item("item:interrupt", { type: "run_interrupt_request", message: "stop" }),
      ),
    ),
    runCurrent({
      unlessInterruptRequested: { requestId: "item:interrupt", resultId: "item:result" },
    }),
    write(
      event(
        "turn-item.updated",
        item("item:result", { type: "run_interrupt_result", message: "stopped" }),
      ),
    ),
    runCurrent({
      unlessInterruptRequested: { requestId: "item:interrupt", resultId: "item:result" },
      effects: [effect("effect:current", { type: "terminal.cleanup" })],
    }),
    write(event("provider-thread.updated", providerThread)),
    owner({}),
    owner({ expectedLastRunOrdinal: 2 }),
    owner({ activeAttemptId: "attempt:2" }),
    unchanged("writeIfProviderThreadUnchanged", providerThread),
    unchanged("writeIfProviderThreadUnchanged", { ...providerThread, status: "error" }),
    write(event("turn-item.updated", storedItem)),
    unchanged("writeIfTurnItemUnchanged", storedItem),
    unchanged("writeIfTurnItemUnchanged", { ...storedItem, text: "y" }),
    write(event("subagent.updated", storedSubagent)),
    unchanged("writeIfSubagentUnchanged", storedSubagent),
    unchanged("writeIfSubagentUnchanged", { ...storedSubagent, prompt: "other" }),
    imported({}),
    imported({ appThreadId: "thread:1" }),
    imported({ nativeThreadRef: null }),
    imported({ nativeThreadRef: { driver: "codex", nativeId: "native:2", strength: "strong" } }),
  ];

  const command = (commandId: string, over: Any) => ({
    op: "commitCommand",
    input: {
      commandId,
      threadId: "thread:1",
      commandType: "thread.message",
      acceptedAt: at(30),
      events: [],
      effects: [],
      ...over,
    },
  });
  const accepted = command("command:1", {
    events: [event("message.updated", message("message:command", { role: "user" }))],
    effects: [effect("effect:a", { type: "provider-turn.start", runId: "run:1" })],
  });
  const fork = (commandId: string, source: string, id: string) =>
    command(commandId, {
      threadId: id,
      commandType: "thread.fork",
      events: [created(id, { forkedFrom: { type: "run", threadId: source, runId: "run:1" } })],
    });
  const rejected = {
    op: "commitRejectedCommand",
    input: {
      commandId: "command:rejected",
      threadId: "thread:1",
      commandType: "thread.stop",
      rejectedAt: at(31),
      error: "No “run” is active.",
    },
  };
  const commands = [
    write(created("thread:1"), event("run.created", run("run:1"))),
    accepted,
    accepted,
    command("command:stop", {
      effects: [effect("effect:stop", { type: "delegated-tasks.stop" })],
      cancelUnsettledEffects: {
        effectTypes: ["provider-turn.start", "checkpoint.capture"],
        reason: "Stopped.",
      },
    }),
    { ...command("command:empty", {}), fails: true },
    command("command:cohort", {
      updateDelegatedCompletionOnlyRunId: "run:1",
      events: [
        event("run.updated", { ...payloads("run.updated")[0], id: "run:1", status: "failed" }),
      ],
    }),
    fork("command:fork", "thread:1", "thread:fork"),
    write(event("thread.deleted", thread("thread:1", { deletedAt: at(40) }))),
    fork("command:fork-late", "thread:1", "thread:late"),
    fork("command:fork-late", "thread:1", "thread:late"),
    fork("command:fork-missing", "thread:none", "thread:late"),
    rejected,
    rejected,
    { ...rejected, input: { ...rejected.input, commandId: "command:1" } },
  ];

  const projects: Array<Any> = [];
  const project = (type: string, payload: Any, over: Any = {}) => {
    const commandId = `command:project:${++ids}`;
    return {
      op: "commitProjectCommand",
      input: {
        commandId,
        projectId: payload.projectId,
        commandType: type,
        acceptedAt: at(32),
        event: {
          eventId: `event:${ids}`,
          aggregateKind: "project",
          aggregateId: payload.projectId,
          occurredAt: at(33),
          commandId,
          causationEventId: null,
          correlationId: commandId,
          metadata: {},
          type,
          payload,
          ...over,
        },
      },
    };
  };
  for (const member of contracts.ApplicationProjectEvent.members) {
    const type = member.fields.type.ast.literal;
    const values = sample(member.fields.payload);
    values.forEach((payload: Any, index: number) =>
      projects.push(project(type, { ...payload, projectId: `project:${index % 7}` })),
    );
    sample(member.fields.metadata).forEach((metadata: Any) =>
      projects.push(project(type, { ...values[0], projectId: "project:0" }, { metadata })),
    );
  }
  projects.push(
    projects[0],
    project("project.meta-updated", {
      projectId: "project:none",
      title: "Nobody",
      updatedAt: at(1),
    }),
    {
      op: "commitRejectedProjectCommand",
      input: {
        commandId: "command:project:no",
        projectId: "project:0",
        commandType: "project.delete",
        rejectedAt: at(34),
        error: "In use.",
      },
    },
    {
      op: "commitRejectedProjectCommand",
      input: {
        commandId: "command:project:no",
        projectId: "project:0",
        commandType: "project.delete",
        rejectedAt: at(35),
        error: "Again.",
      },
    },
    write(created("thread:1")),
    command("command:thread", { events: [event("message.updated", message("message:1"))] }),
    { ...project("project.deleted", { projectId: "project:0", deletedAt: at(36) }), fails: true },
  );
  const last = projects.at(-1);
  last.input = { ...last.input, commandId: "command:thread" };

  const batches = [
    write(created("thread:1"), created("thread:2")),
    {
      op: "providerBatch",
      input: {
        operations: [
          write(event("message.updated", message("message:b1"))),
          write(event("message.updated", message("message:b2", { threadId: "thread:2" }))),
          write(event("provider-thread.updated", providerThread)),
          write(event("node.updated", smallest("node.updated", { id: "node:b1" }))),
          write(event("thread.metadata-updated", thread("thread:1", { title: "Batched" }))),
          write(event("message.updated", message("message:b1", { text: "again" }))),
          {
            op: "writeWithEffects",
            input: {
              events: [event("node.updated", smallest("node.updated", { id: "node:b2" }))],
              effects: [effect("effect:batch", { type: "preview.cleanup" })],
            },
          },
        ],
      },
    },
    {
      op: "providerBatch",
      input: { fail: true, operations: [write(event("message.updated", message("message:lost")))] },
      fails: true,
    },
    { op: "providerBatch", input: { operations: [] } },
    {
      op: "consume",
      input: {
        events: [1, 2, 3, 4].map((index) =>
          event(
            "message.updated",
            message("message:stream", { text: "x".repeat(index), streaming: index < 4 }),
          ),
        ),
      },
    },
    write(event("message.updated", message("message:between"))),
  ];
  const failing = [1, 2, 3].map((index) =>
    event("node.updated", smallest("node.updated", { id: `node:failing:${index}` })),
  );
  batches.push(
    {
      op: "consume",
      input: { events: failing, failAfterEvent: failing[2].id },
      fails: true,
    } as Any,
    write(event("message.updated", message("message:last"))) as Any,
  );

  const requests: Array<Any> = effectRequests.members.flatMap((member: Any) => sample(member));
  const outbox: Array<Any> = [
    ...requests.map((one, index) => ({
      op: "enqueue",
      input: {
        effects: [
          effect(`effect:${index}`, one, index % 5 === 4 ? { availableAt: at(index) } : {}),
        ],
      },
    })),
    { op: "enqueue", input: { effects: [] } },
    // An effect id that exists already keeps its row.
    { op: "enqueue", input: { effects: [effect("effect:0", requests[1])] } },
    { op: "get", input: { effectId: "effect:0" } },
    { op: "get", input: { effectId: "effect:none" } },
    { op: "listByCommandId", input: { commandId: "command:effects" } },
    { op: "firstSteer", input: { threadId: "thread:1", messageId: "s1" } },
    { op: "firstSteer", input: { threadId: "thread:1", messageId: "none" } },
    { op: "nextClaimableAt", input: {} },
  ];
  const claim = (workerId: string, over: Any = {}) => ({
    op: "claimNext",
    input: { workerId, ...over },
  });
  const settle = (op: string, effectId: string, over: Any = {}) => ({
    op,
    input: { effectId, workerId: "worker:1", ...over },
  });
  const settling = [
    {
      op: "enqueue",
      input: {
        effects: [
          effect("effect:continue", { type: "provider-runtime.continue", sourceRunId: "run:1" }),
          effect("effect:title:1", { type: "thread-title.generate", kind: { type: "regenerate" } }),
          effect(
            "effect:title:2",
            { type: "thread-title.generate", kind: { type: "regenerate" } },
            { threadId: "thread:2" },
          ),
          effect(
            "effect:capture",
            { type: "checkpoint.capture", runId: "run:1", scopeId: "scope:1" },
            { threadId: "thread:3" },
          ),
          effect(
            "effect:later",
            { type: "terminal.cleanup" },
            { threadId: "thread:4", availableAt: "2026-05-01T00:01:00.000Z" },
          ),
        ],
      },
    },
    claim("worker:1", { excludeRestartContinuations: true, maxRunningTitleGenerations: 1 }),
    claim("worker:1", { excludeRestartContinuations: true, maxRunningTitleGenerations: 1 }),
    claim("worker:2"),
    claim("worker:1"),
    claim("worker:1"),
    claim("worker:1"),
    { op: "nextClaimableAt", input: { maxRunningTitleGenerations: 1 } },
    { op: "advanceClock", input: { millis: 5_000 } },
    settle("succeed", "effect:title:1"),
    settle("succeed", "effect:title:1"),
    settle("retry", "effect:capture", { error: "Try again.", delayMs: 1_500 }),
    settle("fail", "effect:continue", { error: "It broke." }),
    settle("fail", "effect:continue", { error: "It broke.", workerId: "worker:2" }),
    { op: "nextClaimableAt", input: {} },
    { op: "advanceClock", input: { millis: 1_500 } },
    claim("worker:1"),
    claim("worker:1"),
    {
      op: "enqueue",
      input: {
        effects: [
          effect(
            "effect:steer",
            {
              type: "provider-turn.steer",
              providerSessionId: "ps:1",
              providerThreadId: "pt:1",
              providerTurnId: "turn:1",
              messageId: "message:1",
            },
            { threadId: "thread:5" },
          ),
          effect(
            "effect:start",
            { type: "provider-turn.start", runId: "run:5" },
            { threadId: "thread:6" },
          ),
          effect(
            "effect:respond",
            { type: "runtime-request.respond", providerSessionId: "ps:1", requestId: "request:1" },
            { threadId: "thread:7" },
          ),
        ],
      },
    },
    claim("worker:1"),
    claim("worker:1"),
    { op: "reconcileAfterProcessLoss", input: {} },
    { op: "reconcileAfterProcessLoss", input: {} },
    {
      op: "cancelUnsettled",
      input: { threadId: "thread:3", effectTypes: ["checkpoint.capture"], reason: "Gone." },
    },
    {
      op: "cancelUnsettled",
      input: { threadId: "thread:3", effectTypes: ["checkpoint.capture"], reason: "Gone." },
    },
    { op: "cancelUnsettled", input: { threadId: "thread:4", effectTypes: [], reason: "None." } },
    { op: "pruneSettled", input: {} },
    { op: "advanceClock", input: { millis: 8 * 24 * 60 * 60 * 1000 } },
    { op: "pruneSettled", input: {} },
  ];

  return {
    ...everyEvent,
    search,
    runLifecycle,
    providerRows,
    threadRows,
    positions,
    guards,
    commands,
    projects,
    batches,
    outbox,
    settling,
  };
};
