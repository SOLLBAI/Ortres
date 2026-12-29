/**
 * What a user does with threads. Each flow records what its client was told and the rows it left
 * in the orchestration tables, so two servers that pass differ in neither.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { getProjection, launchThread, waitForRun } from "./flows.mjs";
import { makeGitRepository, sleep, TERMINAL_RUN_STATUSES, unwrapExit } from "./harness.mjs";
import {
  entityOf,
  evenOut,
  histories,
  isQuiet,
  isStopped,
  readRows,
  storedThreads,
} from "./thread-tables.mjs";

const WAIT_MS = 60_000;
/** Holds its turn until the question is answered. */
export const QUESTION = { instanceId: "devReplay", model: "question" };
/** Holds its turn until the write is approved or declined. */
const APPROVAL = { instanceId: "devReplay", model: "approval" };
/** Answers at once: "first fixture turn complete", then "second fixture turn complete". */
export const ANSWERS = { instanceId: "devReplay", model: "multi-turn" };
/** Runs one command that prints a line of JSON. */
const COMMAND = { instanceId: "devReplay", model: "command-output" };

export function expect(condition, message, value) {
  if (!condition) throw new Error(`${message}: ${JSON.stringify(value)?.slice(0, 1500)}`);
}

export function expectEqual(actual, expected, message) {
  const [left, right] = [JSON.stringify(actual), JSON.stringify(expected)];
  if (left === right) return;
  // Around the first difference, as the records are long.
  let at = 0;
  while (left?.[at] === right?.[at]) at += 1;
  const around = (text) => text?.slice(Math.max(0, at - 200), at + 300);
  throw new Error(`${message}: expected …${around(right)}…, got …${around(left)}…`);
}

async function dispatch(client, command) {
  const exit = await client.request("orchestration.dispatchCommand", command);
  return unwrapExit(exit, command.type);
}

/** What a stream says until `isLast` holds for an item, or until it ends. */
function follow(client, tag, payload, isLast) {
  return new Promise((resolve, reject) => {
    const items = [];
    const finish = (settle, value) => {
      clearTimeout(timer);
      settle(value);
    };
    const late = () => finish(reject, new Error(`${tag} said only ${JSON.stringify(items)}`));
    const timer = setTimeout(late, WAIT_MS);
    const subscription = client.stream(
      tag,
      payload,
      (item) => {
        items.push(item);
        if (!isLast(item)) return;
        subscription.interrupt();
        finish(resolve, { items });
      },
      (exit) => finish(resolve, { items, exit }),
    );
  });
}

/** One open thread of the client: what it was told, and the records that follow from it. */
class OpenThread {
  records = new Map();
  items = [];
  sequence = 0;
  #changed = () => {};
  #subscription;
  #client;

  constructor(flow, id) {
    this.flow = flow;
    this.id = id;
  }

  /** Also after a restart, when the client hears a snapshot first and then what is new. */
  async open() {
    const client = this.flow.client;
    this.#client = client;
    this.items = [];
    this.ended = undefined;
    this.#subscription = client.stream(
      "orchestration.subscribeThread",
      { threadId: this.id },
      (item) => {
        if (item.kind === "event" && item.sequence <= this.sequence) return;
        this.items.push(item);
        if (item.kind === "snapshot") {
          this.sequence = item.snapshotSequence;
          for (const run of item.projection.runs) this.records.set(run.id, run);
          for (const request of item.projection.runtimeRequests) {
            this.records.set(request.id, request);
          }
        } else if (item.kind === "event") {
          this.sequence = item.sequence;
          const { payload } = item.event;
          if (payload?.id !== undefined) this.records.set(payload.id, payload);
        }
        this.#changed();
      },
      (exit) => {
        if (this.#client !== client) return;
        this.ended = exit;
        this.#changed();
      },
    );
    await this.until("its snapshot", () => this.items.length > 0);
    return this;
  }

  close() {
    this.#subscription?.interrupt();
  }

  /** Waits until `find` answers something with what the client knows. */
  async until(what, find) {
    const deadline = Date.now() + WAIT_MS;
    for (;;) {
      const found = find();
      if (found) return found;
      const left = deadline - Date.now();
      if (left <= 0 || this.ended !== undefined) {
        const known = [...this.records.values()].map(({ id, status }) => `${id} ${status}`);
        const why =
          this.ended === undefined
            ? "Timed out"
            : `The stream ended with ${JSON.stringify(this.ended)}`;
        throw new Error(`${why} waiting for ${what} in ${this.id}: ${known.join(", ")}`);
      }
      let timer;
      await new Promise((resolve) => {
        this.#changed = resolve;
        timer = setTimeout(resolve, Math.min(left, 1000));
      });
      clearTimeout(timer);
    }
  }

  runOf(message) {
    const id = this.flow.id(message);
    return this.until(`the run of ${message}`, () =>
      [...this.records.values()].find((record) => record.userMessageId === id),
    );
  }

  /** The run of `message` once it is over and, when it completed, has its checkpoint. */
  async over(message, status = "completed") {
    const { id } = await this.runOf(message);
    const run = await this.until(`the end of ${message}`, () => {
      const current = this.records.get(id);
      const over = TERMINAL_RUN_STATUSES.has(current.status);
      return over && (current.status !== "completed" || current.checkpointId !== null)
        ? current
        : undefined;
    });
    if (run.status === "failed" && status !== "failed") {
      const { turnItems } = await this.projection();
      const items = turnItems.filter((item) => item.runId === run.id);
      throw new Error(`The run of ${message} failed: ${JSON.stringify(items)}`);
    }
    expectEqual(run.status, status, `The run of ${message}`);
    return run;
  }

  pending() {
    return this.until("a pending request", () =>
      [...this.records.values()].find(
        (record) => record.status === "pending" && record.responseCapability !== undefined,
      ),
    );
  }

  command(type, name, fields = {}) {
    return dispatch(this.flow.client, {
      type,
      commandId: this.flow.id(name),
      threadId: this.id,
      ...fields,
    });
  }

  send(message, fields = {}) {
    return this.command("message.dispatch", `send-${message}`, {
      createdBy: "user",
      creationSource: "web",
      messageId: this.flow.id(message),
      text: `Text of ${message}`,
      attachments: [],
      dispatchMode: { type: "start_immediately" },
      ...fields,
    });
  }

  queue(message, fields = {}) {
    return this.send(message, { dispatchMode: { type: "queue_after_active" }, ...fields });
  }

  async answer(name) {
    const request = await this.pending();
    const item = await this.until("the question", () =>
      [...this.records.values()].find(
        (record) => record.requestId === request.id && record.questions !== undefined,
      ),
    );
    const answers = item.questions.map((question) => [question.id, question.options[0].label]);
    await this.command("runtime-request.respond", name, {
      requestId: request.id,
      answers: Object.fromEntries(answers),
    });
  }

  async decide(name, decision) {
    const request = await this.pending();
    await this.command("runtime-request.respond", name, { requestId: request.id, decision });
  }

  projection() {
    return getProjection(this.flow.client, this.id);
  }

  /** `role: text` of every message, oldest first. */
  async said() {
    const { messages } = await this.projection();
    return messages.map((message) => `${message.role}: ${message.text}`);
  }
}

/** One user with one project, whose ids start with the name of the flow. */
export class Flow {
  threads = [];
  shell = [];

  constructor(name, context) {
    this.name = name;
    this.context = context;
    this.home = context.home;
    this.workspace = makeGitRepository(NodePath.join(context.backend.tmp, name));
    this.projectId = this.id("project");
  }

  get client() {
    return this.context.client;
  }

  id(name) {
    return `${this.name}-${name}`;
  }

  subscribeShell() {
    this.shellSubscription = this.client.stream("orchestration.subscribeShell", {}, (item) =>
      this.shell.push(item),
    );
  }

  async open() {
    this.subscribeShell();
    await this.mutate("project.create", { title: this.name, workspaceRoot: this.workspace });
  }

  async mutate(type, fields = {}) {
    const exit = await this.client.request("projects.mutate", {
      type,
      commandId: this.id(type),
      projectId: this.projectId,
      ...fields,
    });
    return unwrapExit(exit, type);
  }

  /** A new thread, opened before anything happens in it. */
  async thread(name, modelSelection, fields = {}) {
    const threadId = this.id(name);
    await dispatch(this.client, {
      type: "thread.create",
      createdBy: "user",
      creationSource: "web",
      commandId: this.id(`create-${name}`),
      threadId,
      projectId: this.projectId,
      title: name,
      modelSelection,
      runtimeMode: "full-access",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
      ...fields,
    });
    return this.openThread(name);
  }

  async openThread(name, id = this.id(name)) {
    const thread = await new OpenThread(this, id).open();
    this.threads.push(thread);
    return thread;
  }

  /** Waits until nothing in the thread is still writing. */
  async quietThread(threadId) {
    const deadline = Date.now() + WAIT_MS;
    let calm = 0;
    while (calm < 2) {
      if (Date.now() > deadline) throw new Error(`${this.name}: the effects never end`);
      calm = isQuiet(this.home, [threadId]) ? calm + 1 : 0;
      await sleep(100);
    }
  }

  /**
   * Opens a thread again that was open while something ran in it. What is compared then begins once
   * nothing more happens, so at the same event each time.
   */
  async openAtRest(thread) {
    await this.quiet();
    thread.close();
    this.threads = this.threads.filter((other) => other !== thread);
    return this.openThread(undefined, thread.id);
  }

  async #settled(what, isSettled) {
    const ids = this.threads.map((thread) => thread.id);
    const deadline = Date.now() + WAIT_MS;
    let calm = 0;
    // Twice in a row, since the end of one effect may ask for the next.
    while (calm < 2) {
      if (Date.now() > deadline) throw new Error(`${this.name}: ${what} never end`);
      calm = isSettled(this.home, ids) ? calm + 1 : 0;
      await sleep(100);
    }
  }

  quiet() {
    return this.#settled("the effects", isQuiet);
  }

  /**
   * Stops the server, whatever it does, and starts one on the same folder: the same kind again,
   * or with `nodeAlone` a Node server without ortresd. Every thread must come back as it was,
   * apart from the runs that the stop cut.
   */
  async restart({ nodeAlone = false } = {}) {
    const before = await this.#idleThreads();
    await this.context.restart({ nodeAlone });
    await this.#settled("the runs that the restart cut", isStopped);
    await this.quiet();
    this.shell = [];
    this.subscribeShell();
    for (const thread of this.threads) await thread.open();
    const after = await this.#idleThreads();
    for (const [id, thread] of before) {
      expectEqual(after.get(id), thread, `Thread ${id} after the restart`);
    }
  }

  /** What the user sees of every thread of the server in which nothing runs or waits. */
  async #idleThreads() {
    const threads = new Map();
    for (const { id, busy } of storedThreads(this.home)) {
      if (busy) continue;
      const projection = await getProjection(this.client, id);
      const { runs, messages, turnItems, checkpoints, runtimeRequests } = projection;
      // The end of its provider session counts as a change of the thread.
      const { updatedAt: _, ...thread } = projection.thread;
      threads.set(id, { thread, runs, messages, turnItems, checkpoints, runtimeRequests });
    }
    return threads;
  }

  close() {
    for (const thread of this.threads) thread.close();
    this.shellSubscription?.interrupt();
  }

  /** What the client was told, and what the server stored. */
  async compare(record) {
    await this.quiet();
    const owners = [this.projectId, ...this.threads.map((thread) => thread.id)];
    const rows = readRows(this.home, owners);
    for (const thread of this.threads) {
      const stored = rows
        .filter(
          ({ kind, value }) => kind === "orchestration_events" && value.stream_id === thread.id,
        )
        .map(({ value }) => value.sequence);
      const last = Math.max(0, ...stored);
      if (thread.ended === undefined) {
        await thread.until(`event ${last}`, () => thread.sequence >= last);
      }
    }
    record("rows", evenOut(rows, this.context.maskPaths));
    const read = [];
    for (const { id } of this.threads) {
      const exit = await this.client.request("orchestration.getThreadProjection", { threadId: id });
      // Nodes that began in one millisecond follow their generated ids, so each is a row of its own.
      const { nodes = [], ...shown } = exit.value ?? {};
      const began = nodes.map((node) => `${node.startedAt ?? ""} ${node.id}`);
      expectEqual(began, began.toSorted(), "The order of the nodes");
      read.push({ kind: "projection", value: { id, exit: { ...exit, value: shown } } });
      read.push(...nodes.map((value) => ({ kind: "projection nodes", value })));
    }
    record("client", evenOut([...this.heard(owners), ...read], this.context.maskPaths));
  }

  heard(owners) {
    const events = this.threads.flatMap((thread) =>
      thread.items
        .filter((item) => item.kind === "event")
        .map(({ event }) => ({
          entity: `${thread.id} ${entityOf(event.type, event.payload, thread.id)}`,
          ...event,
          // Node sends the missing key as null, and clients read both the same.
          ...(event.type === "thread.settled" && {
            payload: { limitRecovery: null, ...event.payload },
          }),
        })),
    );
    const told = histories(events).map((value) => ({ kind: "thread events", value }));
    // The shell sends the newest state only, so what was between depends on the clock.
    const newest = new Map();
    for (const item of this.shell) {
      const id = item.project?.id ?? item.projectId ?? item.thread?.id ?? item.threadId;
      if (owners.includes(id)) newest.set(id, item);
    }
    const shell = [...newest.values()].map((value) => ({ kind: "shell", value }));
    return [...told, ...shell];
  }
}

export function threadFlow(name, run) {
  return {
    name,
    threads: true,
    async run(context, record) {
      const flow = new Flow(name, context);
      try {
        await flow.open();
        await run(flow, record);
        await flow.compare(record);
      } finally {
        flow.close();
      }
    },
  };
}

/** The server sweeps by itself too, but nobody can tell when. */
async function sweep(flow) {
  const swept = await flow.client.request("server.runStorageCleanup", {});
  unwrapExit(swept, "server.runStorageCleanup");
}

/** Of deleted threads no text is left. */
function expectGone(flow, ids) {
  const rows = readRows(flow.home, ids);
  const of = (table) => rows.filter(({ kind }) => kind === `orchestration_v2_projection_${table}`);
  expectEqual(
    of("threads").filter(({ value }) => value.deleted_at === null),
    [],
    "The threads that are left",
  );
  expectEqual(
    [...of("messages"), ...of("turn_items")],
    [],
    "What is left of the text of deleted threads",
  );
}

/** A restart in the middle of a turn, with a message in the queue. */
async function cutAndGoOn(flow, name, options) {
  const thread = await flow.thread(name, QUESTION);
  await thread.send(`${name}-cut`);
  await thread.pending();
  await thread.queue(`${name}-queued`, { modelSelection: ANSWERS });
  await thread.runOf(`${name}-queued`);
  await flow.restart(options);
  await thread.over(`${name}-cut`, "cancelled");
  const held = await thread.runOf(`${name}-queued`);
  expect(held.status === "queued" && held.queueHeld === true, "The queue waits for the user", held);
  await thread.command("queue.resume", `${name}-resume`);
  await thread.over(`${name}-queued`);
  expectEqual(
    await thread.said(),
    [
      `user: Text of ${name}-cut`,
      `user: Text of ${name}-queued`,
      "assistant: first fixture turn complete",
    ],
    "The messages after the restart",
  );
}

export const threadFlows = [
  threadFlow("thread-queue", async (flow) => {
    const thread = await flow.thread("a", QUESTION);
    await thread.send("first");
    await thread.pending();
    await thread.queue("second", { modelSelection: ANSWERS });
    await thread.queue("third", { modelSelection: ANSWERS });
    const third = await thread.runOf("third");
    expectEqual(third.status, "queued", "The third message");
    await thread.command("queued-run.edit", "edit", { runId: third.id, text: "Edited" });
    await thread.answer("answer");
    await thread.over("third");
    expectEqual(
      await thread.said(),
      [
        "user: Text of first",
        "assistant: plan questions fixture complete",
        "user: Text of second",
        "assistant: first fixture turn complete",
        "user: Edited",
        "assistant: second fixture turn complete",
      ],
      "The messages",
    );
  }),
  threadFlow("thread-steer", async (flow) => {
    const thread = await flow.thread("a", QUESTION);
    await thread.send("first");
    await thread.pending();
    const { id } = await thread.runOf("first");
    await thread.send("steer", { dispatchMode: { type: "steer_active", targetRunId: id } });
    await flow.quiet();
    await thread.answer("answer");
    await thread.until("the end", () => thread.records.get(id).checkpointId);
  }),
  threadFlow("thread-stop", async (flow) => {
    const thread = await flow.thread("a", QUESTION);
    await thread.send("first");
    await thread.pending();
    await thread.queue("second", { modelSelection: ANSWERS });
    const { id } = await thread.runOf("first");
    await thread.command("run.interrupt", "stop", { runId: id, holdQueue: true });
    await thread.over("first", "interrupted");
    await flow.quiet();
    const held = await thread.runOf("second");
    expect(held.status === "queued" && held.queueHeld === true, "Stop holds the queue", held);
    await thread.command("queue.resume", "resume");
    await thread.over("second");
  }),
  threadFlow("thread-approval", async (flow) => {
    for (const decision of ["accept", "decline"]) {
      const thread = await flow.thread(decision, APPROVAL, { runtimeMode: "approval-required" });
      await thread.send(`${decision}-first`);
      await thread.decide(`${decision}-respond`, decision);
      await thread.over(`${decision}-first`);
      const { runtimeRequests } = await thread.projection();
      expectEqual(
        runtimeRequests.map((request) => [request.status, request.decision]),
        [["resolved", decision]],
        "The request",
      );
    }
  }),
  threadFlow("thread-rollback", async (flow, record) => {
    // Files are only put back in a folder that the thread has for itself.
    const worktreePath = `${flow.workspace}-worktree`;
    const add = ["worktree", "add", "--quiet", "-b", "rollback", worktreePath];
    NodeChildProcess.execFileSync("git", add, { cwd: flow.workspace });
    const thread = await flow.thread("a", QUESTION, { branch: "rollback", worktreePath });
    const found = await flow.client.request("orchestration.getWorktreeThreadIds", { worktreePath });
    expectEqual(
      unwrapExit(found, "orchestration.getWorktreeThreadIds"),
      { threadIds: [thread.id] },
      "The threads of the worktree",
    );
    record("the threads of the worktree", found);
    const file = NodePath.join(worktreePath, "notes.txt");
    for (const message of ["first", "second"]) {
      await thread.send(message);
      await thread.pending();
      NodeFS.writeFileSync(file, `${message}\n`);
      await thread.answer(`answer-${message}`);
      await thread.over(message);
    }
    const { checkpointId } = await thread.runOf("first");
    const { checkpoints } = await thread.projection();
    const { scopeId } = checkpoints.find((checkpoint) => checkpoint.id === checkpointId);
    await thread.command("checkpoint.rollback", "rollback", {
      checkpointId,
      scopeId,
      restoreFiles: true,
    });
    const { id } = await thread.runOf("second");
    await thread.until("the rollback", () => thread.records.get(id).status === "rolled_back");
    await flow.quiet();
    // Git writes the line ends of the system.
    const restored = NodeFS.readFileSync(file, "utf8").trimEnd();
    expectEqual(restored, "first", "The file after the rollback");
    await thread.send("third", { modelSelection: ANSWERS });
    await thread.over("third");
  }),
  threadFlow("thread-fork", async (flow) => {
    const thread = await flow.thread("a", ANSWERS);
    await thread.send("first");
    const { id } = await thread.over("first");
    await dispatch(flow.client, {
      type: "thread.fork",
      createdBy: "user",
      creationSource: "web",
      commandId: flow.id("fork"),
      sourceThreadId: thread.id,
      targetThreadId: flow.id("b"),
      sourcePoint: { type: "run", runId: id },
      title: "Fork",
    });
    const fork = await flow.openThread("b");
    await fork.send("in-fork");
    await fork.over("in-fork");
    await thread.send("in-source");
    await thread.over("in-source");
  }),
  threadFlow("thread-archive", async (flow) => {
    const thread = await flow.thread("a", ANSWERS);
    await thread.send("first");
    await thread.over("first");
    await thread.command("thread.settle", "settle");
    expect((await thread.projection()).thread.settledAt !== null, "Settled");
    await thread.command("thread.archive", "archive");
    expect((await thread.projection()).thread.archivedAt !== null, "Archived");
    await thread.command("thread.unarchive", "unarchive");
    await thread.send("second");
    await thread.over("second");
    const { archivedAt, settledAt } = (await thread.projection()).thread;
    expectEqual([archivedAt, settledAt], [null, null], "The thread after a new message");
  }),
  threadFlow("thread-delete", async (flow) => {
    const [first, second] = [await flow.thread("a", ANSWERS), await flow.thread("b", QUESTION)];
    await first.send("first");
    await first.over("first");
    await second.send("running");
    await second.pending();
    await first.command("thread.delete", "delete");
    await flow.mutate("project.delete", { force: true });
    await flow.quiet();
    await sweep(flow);
    expectGone(flow, [first.id, second.id]);
  }),
  threadFlow("thread-restart", async (flow) => {
    await cutAndGoOn(flow, "a");
  }),
  threadFlow("thread-methods", async (flow, record) => {
    const { client } = flow;
    const ask = async (step, method, payload) => {
      const exit = await client.request(method, payload);
      record(step, exit);
      return exit;
    };
    const nowhere = flow.id("nowhere");

    const command = await flow.thread("command", COMMAND);
    await command.send("run");
    await command.over("run");
    const { turnItems } = await command.projection();
    const { id: itemId } = turnItems.find((item) => item.type === "command_execution");
    for (const [step, target] of [
      ["the output of a command", { threadId: command.id, itemId }],
      ["the output of no command", { threadId: command.id, itemId: nowhere }],
      ["the output in no thread", { threadId: nowhere, itemId }],
    ]) {
      const output = await follow(
        client,
        "orchestration.subscribeCommandOutput",
        target,
        (frame) => !frame.running,
      );
      record(step, output);
    }
    const suggestions = { threadId: command.id };
    const always = () => true;
    record(
      "no suggested prompt",
      await follow(client, "orchestration.subscribePromptSuggestion", suggestions, always),
    );

    // Where systemd holds the agent in a scope this kills it, and whether its turn then ends as
    // failed or as interrupted depends on which the server hears of first. So the
    // answer, the run and the next turn are compared, not the rows of the thread.
    const killed = await flow.thread("killed", QUESTION);
    await killed.send("killed-first");
    await killed.pending();
    const { id: killedRun } = await killed.runOf("killed-first");
    const forceStop = "orchestration.forceStopThread";
    await ask("a force stop", forceStop, { threadId: killed.id, runId: killedRun });
    await killed.over("killed-first", "interrupted");
    await flow.quiet();
    await killed.send("killed-second", { modelSelection: ANSWERS });
    await killed.over("killed-second");
    await flow.quiet();
    const { runs } = await killed.projection();
    record("a thread after a force stop", {
      runs: runs.map(({ status }) => status),
      messages: await killed.said(),
    });
    killed.close();
    flow.threads = flow.threads.filter((thread) => thread !== killed);

    const stopped = await flow.thread("stopped", QUESTION);
    await stopped.send("first");
    await stopped.pending();
    const { id: runId } = await stopped.runOf("first");
    await ask("a force stop of an older run", forceStop, { threadId: stopped.id, runId: nowhere });
    expectEqual((await stopped.runOf("first")).status, "running", "The run that goes on");
    await stopped.command("run.interrupt", "interrupt", { runId });
    await stopped.over("first", "interrupted");
    await flow.quiet();
    await ask("a force stop of a run that is over", forceStop, { threadId: stopped.id, runId });
    await ask("a force stop of no thread", forceStop, { threadId: nowhere });
    await stopped.send("second", { modelSelection: ANSWERS });
    await stopped.over("second");

    const stopWorkflow = "orchestration.stopWorkflow";
    await ask("no such workflow", stopWorkflow, { threadId: stopped.id, subagentId: nowhere });
    await ask("a workflow of no thread", stopWorkflow, { threadId: nowhere, subagentId: nowhere });

    await ask("a message to no thread", "orchestration.dispatchCommand", {
      type: "thread.archive",
      commandId: flow.id("archive-nowhere"),
      threadId: nowhere,
    });
    record(
      "a subscription to no thread",
      await follow(client, "orchestration.subscribeThread", { threadId: nowhere }, always),
    );
  }),
  threadFlow("thread-launch", async (flow, record) => {
    const { client } = flow;
    const launch = (name, fields = {}) =>
      launchThread(client, {
        commandId: flow.id(`launch-${name}`),
        threadId: flow.id(name),
        projectId: flow.projectId,
        title: name,
        modelSelection: ANSWERS,
        initialMessage: { messageId: flow.id(`${name}-first`), text: "Hello", attachments: [] },
        ...fields,
      });
    const setupOf = (threadId, isLast) =>
      follow(client, "subscribeWorktreeSetup", { threadId }, isLast);
    const cancel = (threadId) => client.request("worktreeSetup.cancel", { threadId });

    const launched = await launch("root");
    await waitForRun(client, flow.id("root"), 1);
    await flow.quietThread(flow.id("root"));
    const root = await flow.openThread("root");
    await root.over("root-first");
    await flow.openAtRest(root);
    const repeated = await launch("root");
    record("a launch, twice", [launched.resumed, repeated.resumed]);
    expectEqual(repeated.projection.runs.length, 1, "The runs after the second launch");
    record("the setup of a thread without a worktree", await setupOf(root.id, () => true));
    record("a cancel of no setup", await cancel(root.id));

    // Git runs this hook in the new worktree, so its setup lasts until it is cancelled.
    const hook = NodePath.join(flow.workspace, ".git", "hooks", "post-checkout");
    NodeFS.mkdirSync(NodePath.dirname(hook), { recursive: true });
    NodeFS.writeFileSync(hook, "#!/bin/sh\nsleep 20\n", { mode: 0o755 });
    const threadId = flow.id("worktree");
    const launching = launch("worktree", {
      workspaceStrategy: { type: "worktree", baseRef: "main", branch: "launch/worktree" },
    });
    await setupOf(threadId, (setup) =>
      setup?.stages.some(({ id, status }) => id === "checkout" && status === "running"),
    );
    record("a cancel", await cancel(threadId));
    await launching;
    const { items } = await setupOf(threadId, (setup) => setup?.phase !== "running");
    const { phase, baseRef, stages } = items.at(-1);
    record("a cancelled setup", {
      phase,
      baseRef,
      stages: stages.map(({ id, status }) => ({ id, status })),
    });
    const watcher = await flow.openThread("worktree");
    await watcher.over("worktree-first", "failed");
    await flow.openAtRest(watcher);
  }),
  // From the owner of the threads to a Node server alone and back, each time in the middle of a
  // turn. The threads of all flows before must come through too.
  threadFlow("thread-owners", async (flow) => {
    const threads = {};
    for (const name of ["idle", "archived", "deleted"]) {
      threads[name] = await flow.thread(name, ANSWERS);
      await threads[name].send(`${name}-first`);
      await threads[name].over(`${name}-first`);
    }
    const { idle, archived, deleted } = threads;
    await archived.command("thread.archive", "archive");
    await deleted.command("thread.delete", "delete");
    await flow.quiet();
    await sweep(flow);
    flow.threads = flow.threads.filter((thread) => thread !== deleted);
    for (const [name, options] of [
      ["to-node", { nodeAlone: true }],
      ["back", {}],
    ]) {
      await cutAndGoOn(flow, name, options);
      await idle.send(`idle-${name}`);
      await idle.over(`idle-${name}`);
      expect((await archived.projection()).thread.archivedAt !== null, "Still archived");
      expectGone(flow, [deleted.id]);
    }
    await archived.command("thread.unarchive", "unarchive");
    await archived.send("archived-second");
    await archived.over("archived-second");
  }),
];
