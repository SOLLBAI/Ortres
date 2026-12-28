import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { makeGitRepository, TERMINAL_RUN_STATUSES, unwrapExit } from "./harness.mjs";

let flowCounter = 0;

function makeIds() {
  flowCounter += 1;
  const prefix = flowCounter.toString(16).padStart(8, "0");
  const id = (n) =>
    `${prefix}-${n.toString(16).padStart(4, "0")}-4000-8000-${n.toString(16).padStart(12, "0")}`;
  return {
    projectId: id(1),
    projectCommandId: id(2),
    threadId: id(3),
    launchCommandId: id(4),
    firstMessageId: id(5),
    secondCommandId: id(6),
    secondMessageId: id(7),
    respondCommandId: id(8),
    approvalThreadId: id(9),
    approvalLaunchCommandId: id(10),
    approvalMessageId: id(11),
    branchCommandId: id(12),
    branchProjectId: id(13),
  };
}

function summarizeProjection(projection) {
  const thread = projection.thread ?? {};
  return {
    thread: {
      id: thread.id,
      projectId: thread.projectId,
      title: thread.title,
      providerInstanceId: thread.providerInstanceId,
      modelSelection: thread.modelSelection,
      runtimeMode: thread.runtimeMode,
      interactionMode: thread.interactionMode,
      branch: thread.branch,
      worktreePath: thread.worktreePath,
      createdBy: thread.createdBy,
      creationSource: thread.creationSource,
    },
    runs: (projection.runs ?? []).map((run) => ({
      ordinal: run.ordinal,
      providerInstanceId: run.providerInstanceId,
      modelSelection: run.modelSelection,
      status: run.status,
      userMessageId: run.userMessageId,
      hasCheckpoint: run.checkpointId !== null,
    })),
    messages: (projection.messages ?? []).map((message) => ({
      role: message.role,
      text: message.text,
      streaming: message.streaming ?? false,
    })),
    runtimeRequests: (projection.runtimeRequests ?? []).map((request) => ({
      kind: request.kind,
      status: request.status,
      decision: request.decision ?? null,
      responseType: request.responseCapability?.type ?? null,
    })),
    turnItems: (projection.turnItems ?? []).map((item) => item.item?.type ?? item.type),
    checkpoints: (projection.checkpoints ?? []).map((checkpoint) => ({
      ordinalWithinScope: checkpoint.ordinalWithinScope,
      appRunOrdinal: checkpoint.appRunOrdinal,
      status: checkpoint.status,
      files: (checkpoint.files ?? []).map((file) => ({
        path: file.path,
        kind: file.kind,
        additions: file.additions,
        deletions: file.deletions,
      })),
    })),
  };
}

function waitForThread(client, threadId, condition, timeoutMs = 120_000) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let subscription;
    const runs = new Map();
    const requests = new Map();
    let snapshot;
    const timer = setTimeout(() => {
      finish(reject, new Error(`Timed out waiting on thread ${threadId}`));
    }, timeoutMs);
    const finish = (settle, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      subscription?.interrupt();
      settle(value);
    };
    const evaluate = () => {
      const current = {
        snapshot,
        runs: [...runs.values()],
        requests: [...requests.values()],
      };
      const value = condition(current);
      if (value !== undefined) finish(resolve, value);
    };
    subscription = client.stream(
      "orchestration.subscribeThread",
      { threadId },
      (item) => {
        if (item.kind === "snapshot") {
          snapshot = item.projection;
          for (const run of item.projection.runs ?? []) runs.set(run.id, run);
          for (const request of item.projection.runtimeRequests ?? [])
            requests.set(request.id, request);
          evaluate();
          return;
        }
        if (item.kind === "event") {
          if (item.event.type === "run.updated") {
            runs.set(item.event.payload.id, item.event.payload);
          }
          if (item.event.type === "runtime-request.updated") {
            requests.set(item.event.payload.id, item.event.payload);
          }
        }
        evaluate();
      },
      (exit) => {
        if (!settled && exit?._tag !== "Success") {
          finish(reject, new Error(`subscribeThread ended: ${JSON.stringify(exit).slice(0, 300)}`));
        }
      },
    );
  });
}

function waitForRun(client, threadId, ordinal, timeoutMs = 120_000) {
  return waitForThread(
    client,
    threadId,
    ({ runs, snapshot }) => {
      const run =
        runs.find((candidate) => candidate.ordinal === ordinal) ??
        snapshot?.runs?.find((candidate) => candidate.ordinal === ordinal);
      if (
        run !== undefined &&
        TERMINAL_RUN_STATUSES.has(run.status) &&
        (run.status !== "completed" || run.checkpointId !== null)
      ) {
        return run;
      }
      return undefined;
    },
    timeoutMs,
  );
}

function waitForPendingRequest(client, threadId, timeoutMs = 120_000) {
  return waitForThread(
    client,
    threadId,
    ({ requests, snapshot }) => {
      const all = requests.length > 0 ? requests : (snapshot?.runtimeRequests ?? []);
      return all.find((request) => request.status === "pending");
    },
    timeoutMs,
  );
}

function waitForTerminalSnapshot(client, threadId, terminalId, timeoutMs = 30_000) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let subscription;
    const timer = setTimeout(() => {
      finish(reject, new Error(`Timed out waiting for terminal snapshot ${terminalId}`));
    }, timeoutMs);
    const finish = (settle, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      subscription?.interrupt();
      settle(value);
    };
    subscription = client.stream("terminal.observe", { threadId, terminalId }, (event) => {
      if (event.type === "snapshot") finish(resolve, event.snapshot);
      if (event.type === "error") finish(reject, new Error(event.message));
    });
  });
}

function waitForTerminalMarker(client, threadId, terminalId, marker, timeoutMs = 30_000) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let subscription;
    let output = "";
    let sawSnapshot = false;
    const timer = setTimeout(() => {
      finish(
        reject,
        new Error(
          `Timed out waiting for terminal output; saw ${JSON.stringify(output.slice(-300))}`,
        ),
      );
    }, timeoutMs);
    const finish = (settle, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      subscription?.interrupt();
      settle(value);
    };
    subscription = client.stream("terminal.observe", { threadId, terminalId }, (event) => {
      if (event.type === "snapshot") sawSnapshot = true;
      if (event.type === "output") {
        output += event.data;
        if (output.includes(marker)) finish(resolve, { sawSnapshot, output });
      }
      if (event.type === "error") finish(reject, new Error(event.message));
    });
  });
}

async function createProject(client, ids, workspace, title) {
  const created = unwrapExit(
    await client.request("projects.mutate", {
      type: "project.create",
      commandId: ids.projectCommandId,
      projectId: ids.projectId,
      title,
      workspaceRoot: workspace,
    }),
    "projects.mutate",
  );
  return {
    id: created.id,
    title: created.title,
    workspaceRoot: created.workspaceRoot,
    defaultModelSelection: created.defaultModelSelection,
    scripts: created.scripts,
  };
}

async function launchThread(client, input) {
  return unwrapExit(
    await client.request("orchestration.launchThread", {
      creationSource: "web",
      runtimeMode: "full-access",
      interactionMode: "default",
      workspaceStrategy: { type: "root" },
      generateTitle: false,
      ...input,
    }),
    "orchestration.launchThread",
  );
}

async function getProjection(client, threadId) {
  return unwrapExit(
    await client.request("orchestration.getThreadProjection", { threadId }),
    "orchestration.getThreadProjection",
  );
}

export const flows = [
  {
    name: "open-project-dispatch-turn",
    async run(context, record) {
      const ids = makeIds();
      const workspace = makeGitRepository(NodePath.join(context.backend.tmp, "workspace-open"));
      const project = await createProject(context.client, ids, workspace, "Scenario Project");
      record("project.create", project);

      const entries = unwrapExit(
        await context.client.request("projects.listEntries", { cwd: workspace }),
        "projects.listEntries",
      );
      record("project.listEntries", entries);

      const read = unwrapExit(
        await context.client.request("projects.readFile", {
          cwd: workspace,
          relativePath: "README.md",
        }),
        "projects.readFile",
      );
      record("project.readFile", read);

      const launch = await launchThread(context.client, {
        commandId: ids.launchCommandId,
        threadId: ids.threadId,
        projectId: ids.projectId,
        title: "Scenario thread",
        modelSelection: { instanceId: "devReplay", model: "multi-turn" },
        initialMessage: {
          messageId: ids.firstMessageId,
          text: "Run the first scenario turn",
          attachments: [],
        },
      });
      record("thread.launch", {
        threadId: launch.threadId,
        resumed: launch.resumed,
        sequence: launch.sequence ?? null,
        projection: summarizeProjection(launch.projection),
      });

      const firstRun = await waitForRun(context.client, ids.threadId, 1);
      record("thread.firstRun", { ordinal: firstRun.ordinal, status: firstRun.status });

      const afterFirst = await getProjection(context.client, ids.threadId);
      record("thread.afterFirstTurn", summarizeProjection(afterFirst));

      const dispatched = unwrapExit(
        await context.client.request("orchestration.dispatchCommand", {
          type: "message.dispatch",
          createdBy: "user",
          creationSource: "web",
          commandId: ids.secondCommandId,
          threadId: ids.threadId,
          messageId: ids.secondMessageId,
          text: "Run the second scenario turn",
          attachments: [],
          modelSelection: { instanceId: "devReplay", model: "multi-turn" },
          dispatchMode: { type: "start_immediately" },
        }),
        "orchestration.dispatchCommand(message.dispatch)",
      );
      record("thread.dispatchSecondMessage", dispatched);

      const secondRun = await waitForRun(context.client, ids.threadId, 2);
      record("thread.secondRun", { ordinal: secondRun.ordinal, status: secondRun.status });

      const afterSecond = await getProjection(context.client, ids.threadId);
      record("thread.afterSecondTurn", summarizeProjection(afterSecond));

      const messages = afterSecond.messages ?? [];
      if (
        !messages.some(
          (message) =>
            message.role === "assistant" && message.text?.includes("first fixture turn complete"),
        )
      ) {
        throw new Error("The first replay turn reply is missing from the projection.");
      }
      if (
        !messages.some(
          (message) =>
            message.role === "assistant" && message.text?.includes("second fixture turn complete"),
        )
      ) {
        throw new Error("The second replay turn reply is missing from the projection.");
      }
      context.shared.set("open-workspace", workspace);
      context.shared.set("open-thread", ids.threadId);
    },
  },
  {
    name: "approval-and-diff",
    async run(context, record) {
      const ids = makeIds();
      const workspace = makeGitRepository(NodePath.join(context.backend.tmp, "workspace-approval"));
      await createProject(context.client, ids, workspace, "Approval Project");

      const launch = await launchThread(context.client, {
        commandId: ids.approvalLaunchCommandId,
        threadId: ids.approvalThreadId,
        projectId: ids.projectId,
        title: "Approval thread",
        modelSelection: { instanceId: "devReplay", model: "approval" },
        runtimeMode: "approval-required",
        initialMessage: {
          messageId: ids.approvalMessageId,
          text: "Write the approval fixture file",
          attachments: [],
        },
      });
      record("approval.launch", {
        threadId: launch.threadId,
        resumed: launch.resumed,
        model: launch.projection.thread?.modelSelection,
        runtimeMode: launch.projection.thread?.runtimeMode,
      });

      const pending = await waitForPendingRequest(context.client, ids.approvalThreadId);
      record("approval.pending", {
        kind: pending.kind,
        status: pending.status,
        responseType: pending.responseCapability?.type ?? null,
      });

      const mathPath = NodePath.join(workspace, "src/math.ts");
      const current = NodeFS.readFileSync(mathPath, "utf8");
      NodeFS.writeFileSync(
        mathPath,
        `${current}export const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));\n`,
      );

      const responded = unwrapExit(
        await context.client.request("orchestration.dispatchCommand", {
          type: "runtime-request.respond",
          commandId: ids.respondCommandId,
          threadId: ids.approvalThreadId,
          requestId: pending.id,
          decision: "accept",
        }),
        "orchestration.dispatchCommand(runtime-request.respond)",
      );
      // Absolute sequences include events that race with the response, so they differ by timing.
      record("approval.respond", {
        hasSequence: Number.isInteger(responded.sequence) && responded.sequence > 0,
      });

      const run = await waitForRun(context.client, ids.approvalThreadId, 1);
      record("approval.run", { ordinal: run.ordinal, status: run.status });

      const projection = await getProjection(context.client, ids.approvalThreadId);
      record("approval.projection", summarizeProjection(projection));

      const resolved = (projection.runtimeRequests ?? []).find(
        (request) => request.id === pending.id,
      );
      if (resolved?.status !== "resolved" || resolved.decision !== "accept") {
        throw new Error(
          `Approval request was not resolved as accepted: ${JSON.stringify(resolved)}`,
        );
      }

      const turnDiff = unwrapExit(
        await context.client.request("orchestration.getTurnDiff", {
          threadId: ids.approvalThreadId,
          fromTurnCount: 0,
          toTurnCount: 1,
        }),
        "orchestration.getTurnDiff",
      );
      record("diff.turn", turnDiff);
      if (!String(turnDiff.diff ?? "").includes("clamp")) {
        throw new Error(
          "Turn diff does not include the file change made during the approved turn.",
        );
      }

      const fullDiff = unwrapExit(
        await context.client.request("orchestration.getFullThreadDiff", {
          threadId: ids.approvalThreadId,
          toTurnCount: 1,
        }),
        "orchestration.getFullThreadDiff",
      );
      record("diff.fullThread", fullDiff);
    },
  },
  {
    name: "switch-branch",
    async run(context, record) {
      const workspace = makeGitRepository(NodePath.join(context.backend.tmp, "workspace-branch"));

      const created = unwrapExit(
        await context.client.request("vcs.createRef", {
          cwd: workspace,
          refName: "feature/scenario",
          startPoint: "main",
          switchRef: true,
        }),
        "vcs.createRef",
      );
      record("branch.create", created);
      record(
        "branch.afterCreate",
        NodeFS.readFileSync(NodePath.join(workspace, ".git/HEAD"), "utf8").trim(),
      );

      const switched = unwrapExit(
        await context.client.request("vcs.switchRef", {
          cwd: workspace,
          refName: "main",
        }),
        "vcs.switchRef",
      );
      record("branch.switch", switched);
      record(
        "branch.afterSwitch",
        NodeFS.readFileSync(NodePath.join(workspace, ".git/HEAD"), "utf8").trim(),
      );

      const refs = unwrapExit(
        await context.client.request("vcs.listRefs", { cwd: workspace }),
        "vcs.listRefs",
      );
      record("branch.listRefs", {
        isAtRepositoryRoot: refs.isAtRepositoryRoot,
        isRepo: refs.isRepo,
        hasPrimaryRemote: refs.hasPrimaryRemote,
        refs: (refs.refs ?? []).map((ref) => ({
          name: ref.name,
          isRemote: ref.isRemote,
          current: ref.current,
          isDefault: ref.isDefault,
          worktreePath: ref.worktreePath,
        })),
      });
    },
  },
  {
    name: "terminal-command",
    // A Node server running alone has no terminals.
    ortresdOnly: true,
    async run(context, record) {
      const ids = makeIds();
      const workspace =
        context.shared.get("open-workspace") ??
        makeGitRepository(NodePath.join(context.backend.tmp, "workspace-terminal"));
      let threadId = context.shared.get("open-thread");
      if (threadId === undefined) {
        const project = await createProject(context.client, ids, workspace, "Terminal Project");
        await launchThread(context.client, {
          commandId: ids.launchCommandId,
          threadId: ids.threadId,
          projectId: ids.projectId,
          title: "Terminal thread",
          modelSelection: { instanceId: "devReplay", model: "multi-turn" },
          initialMessage: {
            messageId: ids.firstMessageId,
            text: "Prepare the terminal",
            attachments: [],
          },
        });
        await waitForRun(context.client, ids.threadId, 1);
        threadId = ids.threadId;
        record("terminal.project", project);
      }

      const terminalId = "term-1";
      const opened = unwrapExit(
        await context.client.request("terminal.open", {
          threadId,
          terminalId,
          cwd: workspace,
          cols: 80,
          rows: 24,
        }),
        "terminal.open",
      );
      record("terminal.open", {
        threadId: opened.threadId,
        terminalId: opened.terminalId,
        cwd: opened.cwd,
        cols: opened.cols,
        rows: opened.rows,
        hasPid: typeof opened.pid === "number" && opened.pid > 0,
      });

      const snapshot = await waitForTerminalSnapshot(context.client, threadId, terminalId);
      record("terminal.snapshot", {
        threadId: snapshot.threadId,
        terminalId: snapshot.terminalId,
        cwd: snapshot.cwd,
        cols: snapshot.cols,
        rows: snapshot.rows,
      });

      const marker = "scenario-terminal-ok";
      // A PTY echoes the typed command, so the literal input must not contain the marker.
      const command = `node -e "console.log(['scenario-terminal', 'ok'].join('-'))"`;
      if (command.includes(marker)) {
        throw new Error("The terminal command must not print the marker literally.");
      }
      const outputPromise = waitForTerminalMarker(context.client, threadId, terminalId, marker);
      unwrapExit(
        await context.client.request("terminal.write", {
          threadId,
          terminalId,
          data: `${command}\r`,
        }),
        "terminal.write",
      );
      const observed = await outputPromise;
      record("terminal.output", { markerObserved: true, sawSnapshot: observed.sawSnapshot });

      unwrapExit(
        await context.client.request("terminal.close", { threadId, terminalId }),
        "terminal.close",
      );
      record("terminal.close", { closed: true });
    },
  },
  {
    name: "preview-tabs",
    async run(context, record) {
      const { client } = context;
      const threadId = "scenario-preview";
      const tabs = new Map();
      // Tab ids and the server's epoch are random; the first tab is always `tab-1`.
      const named = (value) => {
        let text = JSON.stringify(value);
        for (const [id, name] of tabs) text = text.replaceAll(id, name);
        return JSON.parse(text);
      };
      const call = async (method, payload) =>
        unwrapExit(await client.request(`preview.${method}`, payload), `preview.${method}`);

      const events = [];
      let wake = () => {};
      const subscription = client.stream("subscribePreviewEvents", {}, (event) => {
        events.push(event);
        wake();
      });
      const eventCount = async (count) => {
        const deadline = setTimeout(() => wake(true), 20_000);
        while (events.length < count) {
          const late = await new Promise((resolve) => {
            wake = resolve;
          });
          if (late === true) throw new Error(`Saw ${events.length} of ${count} preview events`);
        }
        clearTimeout(deadline);
      };
      // Answered by the same server that holds the sessions, after the subscription.
      record("preview.empty", (await call("list", { threadId })).sessions);

      const opened = await call("open", { threadId, url: "localhost:5173", runtime: "desktop" });
      tabs.set(opened.tabId, "tab-1");
      record("preview.open", named(opened));
      const tab = { threadId, tabId: opened.tabId };
      record(
        "preview.resize",
        named(
          await call("resize", { ...tab, viewport: { _tag: "freeform", width: 800, height: 600 } }),
        ),
      );
      record("preview.adjust", named(await call("adjust", { ...tab, zoomFactor: 1.25 })));
      await call("reportStatus", {
        ...tab,
        navStatus: { _tag: "Success", url: "http://localhost:5173/", title: "Scenario" },
        canGoBack: true,
        canGoForward: false,
      });
      record("preview.list", named((await call("list", { threadId })).sessions));
      // Spaces around the id: ortresd leaves this to Node, which must see the same sessions.
      record(
        "preview.listByNode",
        named((await call("list", { threadId: ` ${threadId} ` })).sessions),
      );
      await call("close", tab);
      record("preview.afterClose", (await call("list", { threadId })).sessions);

      await eventCount(5);
      subscription.interrupt();
      record(
        "preview.events",
        named(events).map(({ serverEpoch: _, ...event }) => event),
      );
      if (events.length !== 5) throw new Error(`Expected 5 preview events, saw ${events.length}`);
    },
  },
  {
    name: "pull-request-refreshes",
    async run(context, record) {
      const { client } = context;
      const ids = makeIds();
      // Without a remote there is no host to ask.
      const workspace = makeGitRepository(NodePath.join(context.backend.tmp, "workspace-pulls"));
      await createProject(client, ids, workspace, "Pull Request Project");

      let newest = 0;
      let wake = () => {};
      const subscription = client.stream("pullRequests.subscribeRefreshes", {}, (revision) => {
        newest = Math.max(newest, revision);
        wake();
      });
      const revisionAbove = async (known) => {
        const deadline = setTimeout(() => wake(true), 20_000);
        while (newest <= known) {
          const late = await new Promise((resolve) => {
            wake = resolve;
          });
          if (late === true) throw new Error(`No refresh revision above ${known}`);
        }
        clearTimeout(deadline);
        return newest;
      };
      const invalidate = async () =>
        unwrapExit(
          await client.request("pullRequests.invalidate", {}),
          "pullRequests.invalidate",
        ) ?? null;

      // The first revision may be one that an earlier flow left behind.
      record("pullRequests.invalidate", await invalidate());
      const known = await revisionAbove(0);
      await invalidate();
      record("pullRequests.refreshed", { rose: (await revisionAbove(known)) > known });
      subscription.interrupt();

      const listed = unwrapExit(
        await client.request("pullRequests.list", {
          state: "open",
          involvement: "all",
          projectId: ids.projectId,
        }),
        "pullRequests.list",
      );
      // Versions count from the server's clock.
      const { version } = listed.delta;
      record("pullRequests.list", {
        ...listed,
        delta: { ...listed.delta, version: typeof version },
        poll: {
          ...listed.poll,
          version: listed.poll.version === version,
          etag: listed.poll.etag === `W/"${version}"`,
        },
      });
      if (listed.entries.length !== 0) throw new Error("Expected no pull requests");
    },
  },
];
