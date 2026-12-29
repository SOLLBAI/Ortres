import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

import {
  makeGitRepository,
  reservePort,
  sanitizedEnv,
  sleep,
  TERMINAL_RUN_STATUSES,
  unwrapExit,
} from "./harness.mjs";

let flowCounter = 0;

export function makeIds() {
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

export function summarizeProjection(projection) {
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

export function waitForThread(client, threadId, condition, timeoutMs = 120_000) {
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

export function waitForRun(client, threadId, ordinal, timeoutMs = 120_000) {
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

export function waitForPendingRequest(client, threadId, timeoutMs = 120_000) {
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

export async function createProject(client, ids, workspace, title) {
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

export async function launchThread(client, input) {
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

export async function getProjection(client, threadId) {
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
    name: "server-reads",
    async run({ client }, record) {
      const read = async (tag) => unwrapExit(await client.request(tag, {}), tag);
      const typeOf = (value) =>
        value === null ? "null" : Array.isArray(value) ? "array" : typeof value;
      const types = (value) =>
        Object.fromEntries(Object.entries(value).map(([key, item]) => [key, typeOf(item)]));

      record("server.getHostResources", types(await read("server.getHostResources")));

      // The first probe of a slow CLI can time out, so only the second answer is recorded.
      await read("server.discoverSourceControl");
      const discovery = await read("server.discoverSourceControl");
      record(
        "server.discoverSourceControl",
        Object.fromEntries(
          Object.entries(discovery).map(([group, items]) => [
            group,
            items.map(({ kind, status }) => ({ kind, status })),
          ]),
        ),
      );

      let first;
      let exited;
      const exit = new Promise((resolve) => {
        exited = resolve;
      });
      const received = new Promise((resolve, reject) => {
        first = resolve;
        exit.then((value) => reject(new Error(`Stream ended: ${JSON.stringify(value)}`)));
      });
      const subscription = client.stream("subscribeResourceMonitor", {}, first, exited);
      const snapshot = await received;
      // The counts and states inside change from one sample to the next, so only the names count.
      record("subscribeResourceMonitor.first", types(snapshot));
      record(
        "subscribeResourceMonitor.fields",
        Object.fromEntries(
          ["groups", "power", "attribution", "health"].map((key) => [
            key,
            Object.keys(snapshot[key]).sort(),
          ]),
        ),
      );
      subscription.interrupt();
      // Node ends an interrupted stream with a success or an interrupt, so only the end counts.
      await exit;
      record("subscribeResourceMonitor.unsubscribed", true);
    },
  },
  {
    name: "server-config",
    async run({ client, backend }, record) {
      const method = "server.getConfig";
      const ask = async () => unwrapExit(await client.request(method, {}), method);
      // The first question makes Node create its identity, so ortresd leaves that one to Node.
      await ask();
      const { lastEventLoopStall: _, providers, ...config } = await ask();
      const { sessionCookieName, ...auth } = config.auth;
      const { identityPublicKey, identityPublicKeyFingerprint, ...security } =
        config.transportSecurity;
      record(method, {
        ...config,
        auth: { ...auth, sessionCookieName: typeof sessionCookieName },
        transportSecurity: {
          ...security,
          keyLength: identityPublicKey.length,
          fingerprint: /^([0-9A-F]{4}-){3}[0-9A-F]{4}$/.test(identityPublicKeyFingerprint),
        },
        directEndpoints: JSON.parse(
          JSON.stringify(config.directEndpoints).replaceAll(String(backend.port), "<PORT>"),
        ),
        providers: providers.map(({ instanceId }) => instanceId),
      });
      if (backend.backend !== "ortresd") return;
      const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
      const last = NodeFS.readFileSync(log, "utf8")
        .split("\n")
        .findLast((line) => line.includes(`"m":"${method}"`));
      if (JSON.parse(last).o !== "answered") throw new Error("ortresd left the config to Node");
    },
  },
  {
    name: "linked-environments",
    async run({ client, repoRoot, startPeer }, record) {
      const call = (method, payload) => client.request(`peerLinks.${method}`, payload);
      const ok = async (method, payload) =>
        unwrapExit(await call(method, payload), `peerLinks.${method}`);
      const refused = async (method, payload) => {
        const { _tag, reason } = (await call(method, payload)).cause?.[0]?.error ?? {};
        return { _tag, reason };
      };
      const enable = async (server, linkedEnvironmentsEnabled) =>
        unwrapExit(
          await server.request("server.updateSettings", { patch: { linkedEnvironmentsEnabled } }),
          "server.updateSettings",
        );
      const linkTo = (url, pairingCode) => ({ url, pairingCode, access: "read-only" });

      // Node may answer this one, after which ortresd owns the links and answers the rest.
      record("peerLinks.empty", await ok("list", {}));
      record(
        "peerLinks.unlinkUnknown",
        await ok("unlink", { environmentId: "scenario-unknown-environment" }),
      );
      const closed = `http://127.0.0.1:${await reservePort()}`;
      record("peerLinks.linkWhileOff", await refused("link", linkTo(closed, "SCENARIO")));
      await enable(client, true);
      record("peerLinks.linkClosedPort", await refused("link", linkTo(closed, "SCENARIO")));

      const peer = await startPeer();
      try {
        await enable(peer.client, true);
        const issued = NodeChildProcess.execFileSync(
          process.execPath,
          [
            "apps/server/src/bin.ts",
            "auth",
            "pairing",
            "create",
            "--base-dir",
            peer.home,
            "--json",
          ],
          { cwd: repoRoot, env: sanitizedEnv(), encoding: "utf8", timeout: 60_000 },
        );
        const link = await ok("link", linkTo(peer.origin, JSON.parse(issued).credential));
        // The label is this machine's name, and the port is a new one each run.
        const named = (value) => ({
          ...value,
          environmentId: value.environmentId === link.environmentId ? "<PEER_ENV>" : "?",
          label: value.label === link.label ? "<LABEL>" : "?",
          urls: value.urls.map((url) => (url === peer.origin ? "<PEER>" : url)),
        });
        record("peerLinks.link", named(link));
        record("peerLinks.list", (await ok("list", {})).links.map(named));
        record("peerLinks.unlink", await ok("unlink", { environmentId: link.environmentId }));
        record("peerLinks.afterUnlink", await ok("list", {}));
      } finally {
        await peer.stop();
        await enable(client, false);
      }
    },
  },
  {
    name: "change-settings",
    async run({ client, backend }, record) {
      const userdata = NodePath.join(backend.home, "userdata");
      const secret = NodePath.join(userdata, "secrets", "voice-cloud-openai.bin");
      const saved = () => ({
        file: JSON.parse(NodeFS.readFileSync(NodePath.join(userdata, "settings.json"), "utf8")),
        secret: NodeFS.existsSync(secret) ? NodeFS.readFileSync(secret, "utf8") : null,
      });
      // Node publishes these, also for what ortresd wrote.
      const seen = [];
      let wake = () => {};
      const subscription = client.stream("subscribeServerConfig", {}, (event) => {
        if (event.type === "settingsUpdated") seen.push(event.payload.settings);
        wake();
      });
      const published = async (matches) => {
        const deadline = setTimeout(() => wake(true), 20_000);
        while (!seen.some(matches)) {
          const late = await new Promise((resolve) => {
            wake = resolve;
          });
          if (late === true) throw new Error("No subscriber heard of the change");
        }
        clearTimeout(deadline);
        return true;
      };
      const update = async (patch) =>
        unwrapExit(
          await client.request("server.updateSettings", { patch }),
          "server.updateSettings",
        );

      const changed = await update({
        addProjectBaseDirectory: "~/scenario",
        cloudSpeechCredentials: { openai: "fake-scenario" },
      });
      record("server.updateSettings", changed);
      record("server.updateSettings.saved", saved());
      record(
        "server.updateSettings.published",
        await published((settings) => settings.addProjectBaseDirectory === "~/scenario"),
      );
      record(
        "server.getSettings",
        unwrapExit(await client.request("server.getSettings", {}), "server.getSettings"),
      );
      if (saved().secret !== "fake-scenario") throw new Error("The secret was not stored");

      seen.length = 0;
      await update({ addProjectBaseDirectory: "", cloudSpeechCredentials: { openai: "" } });
      record("server.updateSettings.restored", saved());
      await published((settings) => settings.addProjectBaseDirectory === "");
      if (saved().secret !== null) throw new Error("The secret was not removed");
      if (backend.backend === "ortresd") {
        const answered = NodeFS.readFileSync(
          NodePath.join(userdata, "logs", "ortresd-rpc.ndjson"),
          "utf8",
        )
          .split("\n")
          .filter((line) => line.includes('"m":"server.updateSettings"'))
          .map((line) => JSON.parse(line).o);
        if (answered.length === 0 || answered.some((outcome) => outcome !== "answered")) {
          throw new Error(`ortresd left settings to Node: ${answered.join(", ")}`);
        }
      }
      subscription.interrupt();
    },
  },
  {
    name: "server-config-stream",
    async run({ client, backend }, record) {
      const userdata = NodePath.join(backend.home, "userdata");
      const call = async (method, payload) =>
        unwrapExit(await client.request(method, payload), method);
      // Node makes its identity on the first question, and the first probes end here.
      await call("server.getConfig", {});
      const refreshed = await call("server.refreshProviders", {});
      record(
        "server.refreshProviders",
        refreshed.providers.map(({ instanceId, enabled }) => ({ instanceId, enabled })),
      );
      record(
        "server.refreshProviders.omitted",
        await call("server.refreshProviders", { instanceId: "codex", omitProviders: true }),
      );
      const [forCwd] = (
        await call("server.refreshProviders", {
          instanceId: "codex",
          cwd: backend.home,
          workspaceSnapshotsOnDemand: true,
          providerCatalogsOnDemand: true,
          machineCatalog: true,
          usageLimitsCommand: true,
        })
      ).providers;
      record("server.refreshProviders.cwd", {
        instanceId: forCwd.instanceId,
        lists: [forCwd.models, forCwd.slashCommands, forCwd.skills],
        digest: forCwd.catalogDigest,
        snapshots: forCwd.workspaceSnapshots.map(({ slashCommands, skills }) => ({
          slashCommands,
          skills,
        })),
      });

      const { providerInstances } = await call("server.getSettings", {});
      const useCodex = (enabled) => {
        const codex = { driver: "codex", ...providerInstances.codex, enabled };
        return call("server.updateSettings", {
          patch: { providerInstances: { ...providerInstances, codex } },
        });
      };
      const seen = [];
      let wake = () => {};
      const options = {
        environmentThemes: true,
        usageLimitSources: true,
        usageLimitsCommand: true,
        workspaceSnapshotsOnDemand: true,
        providerCatalogsOnDemand: true,
        providerCatalogDigests: true,
        providerStatusDeltas: true,
      };
      const subscription = client.stream("subscribeServerConfig", options, (event) => {
        seen.push(event);
        wake();
      });
      const heard = async (what, type, holds = () => true) => {
        const deadline = Date.now() + 30_000;
        const matches = (event) => event.type === type && holds(event.payload ?? event.config);
        while (!seen.some(matches)) {
          if (Date.now() > deadline) throw new Error(`No subscriber heard of ${what}`);
          await Promise.race([new Promise((resolve) => (wake = resolve)), sleep(500)]);
        }
        return seen.find(matches).payload;
      };
      try {
        await heard("the first themes", "environmentThemesUpdated");
        const [{ type, config }] = seen;
        const { providers, serverTime: _t, lastEventLoopStall: _s, ...rest } = config;
        const { directEndpoints: _d, remoteOpenTargets: _r, auth: _a, ...stable } = rest;
        const { identityPublicKey: _k, identityPublicKeyFingerprint: _f, ...security } =
          stable.transportSecurity;
        record("subscribeServerConfig.first", {
          type,
          config: { ...stable, transportSecurity: security },
          providers: providers.map((provider) => ({
            instanceId: provider.instanceId,
            enabled: provider.enabled,
            digest: provider.catalogDigest,
            hasSnapshots: "workspaceSnapshots" in provider,
          })),
        });
        record(
          "subscribeServerConfig.sources",
          await heard("the usage limit sources", "usageLimitSourcesUpdated"),
        );
        await call("server.upsertKeybinding", { key: "mod+shift+y", command: "terminal.toggle" });
        const isBound = ({ keybindings }) => JSON.stringify(keybindings).includes('"key":"y"');
        record(
          "subscribeServerConfig.keybindings",
          await heard("the keybinding", "keybindingsUpdated", isBound),
        );
        NodeFS.mkdirSync(NodePath.join(userdata, "themes"), { recursive: true });
        NodeFS.writeFileSync(
          NodePath.join(userdata, "themes", "scenario.json"),
          JSON.stringify({
            name: "Scenario",
            appearance: "dark",
            canvas: "#101010",
            accent: "#ff0000",
          }),
        );
        record(
          "subscribeServerConfig.themes",
          await heard("the theme", "environmentThemesUpdated", ({ themes }) => themes.length > 0),
        );
        await useCodex(false);
        const off = ({ providers }) =>
          providers.some(({ instanceId, enabled }) => instanceId === "codex" && !enabled);
        const { settings } = await heard(
          "the setting",
          "settingsUpdated",
          (payload) => payload.settings.providerInstances.codex?.enabled === false,
        );
        record("subscribeServerConfig.settings", settings.providerInstances.codex);
        const delta = await heard("the provider", "providerStatusDeltas", off);
        record("subscribeServerConfig.delta", {
          providers: delta.providers.map(({ instanceId, enabled }) => ({ instanceId, enabled })),
          // Nothing of the others changed.
          lists: delta.providers
            .filter(({ instanceId }) => instanceId !== "codex")
            .some((provider) => provider.models ?? provider.slashCommands ?? provider.skills),
          keys: Object.keys(delta),
        });
      } finally {
        subscription.interrupt();
        await call("server.updateSettings", { patch: { providerInstances } });
      }
      if (backend.backend !== "ortresd") return;
      const log = NodePath.join(userdata, "logs", "ortresd-rpc.ndjson");
      const left = NodeFS.readFileSync(log, "utf8")
        .split("\n")
        .filter((line) => /"m":"(server.refreshProviders|subscribeServerConfig)"/.test(line))
        .map((line) => JSON.parse(line))
        .filter(({ o }) => o === "handed_back" || o === "forwarded");
      if (left.length > 0) throw new Error(`ortresd left work to Node: ${JSON.stringify(left)}`);
    },
  },
  {
    name: "model-servers",
    async run({ client, backend }, record) {
      const port = await reservePort();
      // Serves one model that refuses images.
      const models = NodeHttp.createServer(async (request, response) => {
        let body = "";
        for await (const chunk of request) body += chunk;
        const answer = (status, value) => {
          response.writeHead(status, { "content-type": "application/json" });
          response.end(JSON.stringify(value));
        };
        if (request.headers.authorization !== "Bearer fake-scenario") return answer(401, {});
        if (request.url === "/v1/models") {
          return answer(200, { data: [{ id: "scenario", owned_by: "vllm" }] });
        }
        if (request.url !== "/v1/chat/completions" || !body.includes("messages")) {
          return answer(request.url === "/v1/chat/completions" ? 400 : 404, {});
        }
        if (body.includes("image_url")) return answer(400, { error: "no images" });
        answer(200, { choices: [{ message: { content: "None." }, finish_reason: "stop" }] });
      });
      await new Promise((resolve) => models.listen(port, "127.0.0.1", resolve));
      const withoutPort = (value) =>
        JSON.parse(JSON.stringify(value).replaceAll(String(port), "<PORT>"));
      let heard = () => {};
      const published = new Promise((resolve) => {
        heard = resolve;
      });
      const subscription = client.stream("subscribeServerConfig", {}, (event) => {
        const servers = event.payload?.inferenceServers ?? [];
        if (servers.some((server) => server.models[0]?.capabilities?.image)) heard(servers);
      });
      const call = async (method, payload) =>
        unwrapExit(await client.request(method, payload), method);
      try {
        const server = {
          displayName: "Scenario",
          baseUrl: `http://127.0.0.1:${port}/v1`,
          apiKey: "fake-scenario",
          enabled: true,
        };
        await call("server.updateSettings", { patch: { inferenceServers: { scenario: server } } });
        // Right after the change, which the answer must show already.
        const probed = await call("server.refreshInferenceServers", { id: "scenario" });
        record("server.refreshInferenceServers", withoutPort(probed));
        if (probed.inferenceServers[0]?.status !== "ready") throw new Error("Expected it ready");
        record(
          "server.checkInferenceModelImages",
          await call("server.checkInferenceModelImages", {
            serverId: "scenario",
            model: "scenario",
          }),
        );
        const late = setTimeout(() => heard(null), 20_000);
        const servers = await published;
        clearTimeout(late);
        if (servers === null) throw new Error("No subscriber heard of the check");
        record("subscribeServerConfig.inferenceServers", withoutPort(servers));
        await call("server.updateSettings", { patch: { inferenceServers: { scenario: null } } });
        record(
          "server.refreshInferenceServers.removed",
          await call("server.refreshInferenceServers", {}),
        );
        if (backend.backend === "ortresd") {
          const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
          const answered = NodeFS.readFileSync(log, "utf8")
            .split("\n")
            .filter((line) => /"m":"server\.(refreshInference|checkInference)/.test(line))
            .map((line) => JSON.parse(line).o);
          if (answered.length === 0 || answered.some((outcome) => outcome !== "answered")) {
            throw new Error(`ortresd left model servers to Node: ${answered.join(", ")}`);
          }
        }
      } finally {
        subscription.interrupt();
        models.close();
        models.closeAllConnections();
      }
    },
  },
  {
    name: "check-secret",
    async run({ client, backend }, record) {
      const call = async (method, payload) =>
        unwrapExit(await client.request(method, payload), method);
      const vault = {
        kind: "one_password",
        label: "Scenario vault",
        config: { account: "scenario" },
      };
      await call("server.updateSettings", { patch: { secretProviders: { scenario: vault } } });
      // Not a 1Password reference, so no `op` of this machine is run.
      const source = { provider: "scenario", reference: "no-reference" };
      const checked = await call("server.checkSecretSource", { source });
      record("server.checkSecretSource", checked);
      if (checked._tag !== "Failed" || !checked.detail.includes("Scenario vault")) {
        throw new Error("Expected a failed check that names the provider");
      }
      await call("server.updateSettings", { patch: { secretProviders: { scenario: null } } });
      if (backend.backend === "ortresd") {
        const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
        const answered = NodeFS.readFileSync(log, "utf8")
          .split("\n")
          .filter((line) => line.includes('"m":"server.checkSecretSource"'))
          .map((line) => JSON.parse(line).o);
        if (answered.join() !== "answered") {
          throw new Error(`ortresd left the secret check to Node: ${answered.join(", ")}`);
        }
      }
    },
  },
  {
    name: "usage-limit-source",
    async run({ client, backend }, record) {
      const redeemed = [];
      // A hub with one Codex account. It asks no provider.
      const hub = NodeHttp.createServer(async (request, response) => {
        let body = "";
        for await (const chunk of request) body += chunk;
        const answer = (status, value) => {
          response.writeHead(status, { "content-type": "application/json" });
          response.end(JSON.stringify(value));
        };
        if (request.headers.authorization !== "Bearer fake-scenario") return answer(401, {});
        const route = request.url.replace("/v0/management/", "");
        if (route === "auth-files") {
          const file = { id: "scenario.json", auth_index: "1", provider: "codex" };
          return answer(200, { files: [file] });
        }
        if (route === "reset-quota") return answer(200, {});
        if (route !== "api-call") return answer(404, {});
        const { url, data } = JSON.parse(body);
        const upstream = (value) => answer(200, { status_code: 200, body: JSON.stringify(value) });
        if (url.endsWith("/consume")) {
          redeemed.push(JSON.parse(data).credit_id);
          return upstream({ code: "reset" });
        }
        if (url.endsWith("/rate-limit-reset-credits")) return upstream({ credits: [] });
        const used = redeemed.length === 0 ? 90 : 0;
        upstream({ plan_type: "plus", rate_limit: { primary_window: { used_percent: used } } });
      });
      const port = await reservePort();
      await new Promise((resolve) => hub.listen(port, "127.0.0.1", resolve));
      const seen = [];
      let wake = () => {};
      const subscription = client.stream(
        "subscribeServerConfig",
        { usageLimitSources: true },
        (event) => {
          if (event.type !== "usageLimitSourcesUpdated") return;
          seen.push(event.payload.sources);
          wake();
        },
      );
      const heard = async (what, holds) => {
        const deadline = Date.now() + 30_000;
        while (!holds(seen.at(-1))) {
          if (Date.now() > deadline) throw new Error(`No subscriber heard of ${what}`);
          await Promise.race([new Promise((resolve) => (wake = resolve)), sleep(500)]);
        }
        const text = JSON.stringify(seen.at(-1));
        if (text.includes("fake-scenario")) throw new Error("A subscriber was sent the key");
        record(
          `subscribeServerConfig.${what}`,
          JSON.parse(text.replaceAll(String(port), "<PORT>")),
        );
      };
      const usedPercent = (sources) =>
        sources?.[0]?.accounts[0]?.usageLimits?.windows[0]?.usedPercent;
      const call = async (method, payload) =>
        unwrapExit(await client.request(method, payload), method);
      const change = (scenario) =>
        call("server.updateSettings", { patch: { usageLimitSources: { scenario } } });
      try {
        await change({
          kind: "cliproxy",
          label: "Scenario hub",
          url: `http://127.0.0.1:${port}`,
          managementKey: "fake-scenario",
          enabled: true,
        });
        await heard("read", (sources) => usedPercent(sources) === 90);
        const credit = { accountId: "scenario.json", creditId: "scenario-credit" };
        const method = "provider.consumeResetCredit";
        record(method, await call(method, { sourceId: "scenario", ...credit }));
        await heard("redeemed", (sources) => usedPercent(sources) === 0);
        record(`${method}.unknown`, await client.request(method, { sourceId: "gone", ...credit }));
        if (redeemed.join() !== "scenario-credit") {
          throw new Error(`Expected one redemption, not ${redeemed.length}`);
        }
        await change(null);
        await heard("removed", (sources) => sources?.length === 0);
        if (backend.backend === "ortresd") {
          const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
          const outcomes = NodeFS.readFileSync(log, "utf8")
            .split("\n")
            .filter((line) => line.includes(`"m":"${method}"`))
            .map((line) => JSON.parse(line).o);
          if (outcomes.join() !== "answered,failed") {
            throw new Error(`ortresd left reset credits to Node: ${outcomes.join(", ")}`);
          }
        }
      } finally {
        subscription.interrupt();
        hub.close();
        hub.closeAllConnections();
      }
    },
  },
  {
    name: "provider-sign-in",
    async run({ client, backend, repoRoot }, record) {
      const instanceId = "scenarioSignIn";
      const folder = NodePath.join(backend.tmp, "sign-in-agent");
      NodeFS.mkdirSync(folder, { recursive: true });
      const until = async (what, holds) => {
        const deadline = Date.now() + 30_000;
        for (;;) {
          const held = await holds();
          if (held) return held;
          if (Date.now() > deadline) throw new Error(`Waited too long for ${what}`);
          await sleep(50);
        }
      };
      const ok = async (tag, payload) => unwrapExit(await client.request(tag, payload), tag);
      const shown = ({ flowId, ...state }) => ({ ...state, hasFlow: flowId !== null });
      const settings = await ok("server.getSettings", {});
      const useInstances = (providerInstances) =>
        ok("server.updateSettings", { patch: { providerInstances } });
      // What clients are told of the account, which Node reads from the agent itself.
      const provider = async () =>
        (await ok("server.getConfig", {})).providers.find((one) => one.instanceId === instanceId);
      const account = (status) =>
        until(
          `the provider to be ${status}`,
          async () => (await provider())?.auth.status === status,
        );

      await useInstances({
        ...settings.providerInstances,
        [instanceId]: {
          driver: "acpRegistry",
          displayName: "Scenario sign-in",
          enabled: true,
          config: {
            source: "local",
            commandPath: process.execPath,
            commandArgs: [
              NodePath.join(repoRoot, "rust/fixtures/golden/provider.auth/agent.cjs"),
              "signin",
              folder,
            ],
          },
        },
      });
      await account("unauthenticated");

      let state;
      const subscription = client.stream("provider.auth.subscribe", { instanceId }, (value) => {
        state = value;
      });
      const settled = async (phase) => {
        await until(`the phase ${phase}`, () => state?.phase === phase);
        return shown(state);
      };
      await until("the sign-in methods", () => state?.methods?.length > 0);
      record("provider.auth.subscribe", shown(state));

      const start = () => ok("provider.auth.start", { instanceId, methodId: "browser" });
      const started = await start();
      record("provider.auth.start", shown(started));
      record("provider.auth.start.waiting", await settled("waiting"));
      const flow = { instanceId, flowId: started.flowId };
      // No ACP agent takes the address a browser ended on.
      const completed = await client.request("provider.auth.complete", {
        ...flow,
        callbackUrl: "http://localhost/callback",
      });
      record("provider.auth.complete", completed);
      await ok("provider.auth.respond", {
        ...flow,
        interactionId: state.interaction.id,
        response: { type: "browser", action: "accept" },
      });
      record("provider.auth.respond.succeeded", await settled("succeeded"));
      await account("authenticated");

      record("provider.auth.logout", shown(await ok("provider.auth.logout", { instanceId })));
      await account("unauthenticated");
      record(
        "provider.auth.logout.signedIn",
        NodeFS.existsSync(NodePath.join(folder, "signed-in")),
      );

      const asked = NodeFS.readFileSync(NodePath.join(folder, "requests.ndjson"), "utf8");
      const methods = asked
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line).method);
      // The name in ACP v1, which this agent speaks.
      record(
        "provider.auth.logout.method",
        methods.filter((method) => method.endsWith("logout")),
      );

      const again = await start();
      await settled("waiting");
      record(
        "provider.auth.cancel",
        shown(await ok("provider.auth.cancel", { instanceId, flowId: again.flowId })),
      );
      record("provider.auth.cancel.cancelled", await settled("cancelled"));

      const absent = { instanceId: "scenarioAbsent" };
      record("provider.auth.start.absent", await client.request("provider.auth.start", absent));
      record("provider.auth.logout.absent", await client.request("provider.auth.logout", absent));

      const pids = NodeFS.readFileSync(NodePath.join(folder, "pids"), "utf8").trim().split("\n");
      const isRunning = (pid) => {
        try {
          process.kill(Number(pid), 0);
          return true;
        } catch {
          return false;
        }
      };
      await until("every agent to end", () => !pids.some(isRunning));
      // A new start is another sign-in, not the one before it.
      const last = await start();
      record("provider.auth.start.fresh", last.flowId !== again.flowId);
      await ok("provider.auth.cancel", { instanceId, flowId: last.flowId });
      subscription.interrupt();

      if (backend.backend === "ortresd") {
        const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
        const expected = {
          subscribe: ["answered"],
          start: ["answered", "answered", "handed_back", "answered"],
          complete: ["failed"],
          respond: ["answered"],
          logout: ["answered", "handed_back"],
          cancel: ["answered", "answered"],
        };
        // Another thread writes the log.
        let outcomes;
        await until("the RPC log", () => {
          const lines = NodeFS.readFileSync(log, "utf8").trim().split("\n").map(JSON.parse);
          outcomes = Object.fromEntries(
            Object.keys(expected).map((name) => [
              name,
              lines.filter(({ m }) => m === `provider.auth.${name}`).map(({ o }) => o),
            ]),
          );
          return outcomes.cancel.length >= expected.cancel.length;
        });
        if (JSON.stringify(outcomes) !== JSON.stringify(expected)) {
          throw new Error(`Not answered as expected: ${JSON.stringify(outcomes)}`);
        }
      }
      await useInstances(settings.providerInstances);
      await until("the provider to be gone", async () => (await provider()) === undefined);
      const left = NodeFS.readFileSync(NodePath.join(folder, "pids"), "utf8").trim().split("\n");
      await until("every agent to end", () => !left.some(isRunning));
    },
  },
  {
    name: "relay-and-sign-in",
    async run({ client }, record) {
      const ok = async (tag, payload) => unwrapExit(await client.request(tag, payload), tag);
      const { status, source, version } = await ok("cloud.getRelayClientStatus", {});
      record("cloud.getRelayClientStatus", { status, source, version });
      const github = { provider: "github", host: "github.com" };
      record(
        "sourceControl.signInCancel",
        (await ok("sourceControl.signInCancel", github)) ?? null,
      );
      record("sourceControl.signOut", (await ok("sourceControl.signOut", github)) ?? null);
      // A forge with no app sign-in, for one error body.
      const gitlab = await client.request("sourceControl.signOut", {
        provider: "gitlab",
        host: "gitlab.com",
      });
      const { _tag, reason, detail } = gitlab.cause?.[0]?.error ?? {};
      record("sourceControl.signOut.unsupported", { _tag, reason, detail });
      if (reason !== "unsupported") throw new Error(`Expected unsupported, got ${reason}`);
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
