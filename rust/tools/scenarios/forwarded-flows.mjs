/**
 * What Node still does for a client while ortresd runs the threads: it resolves files, profiles and
 * folders, and then leaves the write to ortresd.
 */
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { launchThread } from "./flows.mjs";
import { makeGitRepository, unwrapExit } from "./harness.mjs";
import { ANSWERS, expect, expectEqual, QUESTION, threadFlow } from "./thread-flows.mjs";

const PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
  "base64",
);
const NOTEBOOK = Buffer.from(
  JSON.stringify({
    cells: [{ cell_type: "markdown", source: ["# Survey\n", "Vessel: Larkspur"] }],
  }),
);

/** Uploads a file as the composer does, and answers it as the attachment of a message. */
async function upload(flow, name, bytes, { type = "file", mimeType = "text/plain" } = {}) {
  const { client, backend } = flow.context;
  const file = { type, name, mimeType, sizeBytes: bytes.length };
  const exit = await client.request("attachments.createUploadUrl", file);
  const { attachmentId, relativeUrl } = unwrapExit(exit, "attachments.createUploadUrl");
  const stored = await fetch(`${backend.origin}${relativeUrl}`, { method: "POST", body: bytes });
  expect(stored.ok, `The upload of ${name}`, stored.status);
  return { ...file, id: attachmentId };
}

function contextOf(attachments) {
  return {
    version: 1,
    records: attachments.map(({ type, id, name, mimeType, sizeBytes }, index) => ({
      version: 1,
      kind: type,
      contextId: `${type}_${index}`,
      label: name,
      attachmentId: id,
      name,
      mimeType,
      sizeBytes,
    })),
  };
}

/** The files that the threads of the flow have for themselves, by what follows their random part. */
function threadFiles(flow) {
  const folder = NodePath.join(flow.home, "userdata", "attachments");
  return NodeFS.readdirSync(folder)
    .filter((name) => name.startsWith(flow.name))
    .map((name) => ({
      name: name.replace(/[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}/, "<ID>"),
      content: NodeCrypto.createHash("sha256")
        .update(NodeFS.readFileSync(NodePath.join(folder, name)))
        .digest("base64url"),
    }))
    .sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
}

/** Sends commands whatever the server says to them, and records its answers. */
function asker(flow, record) {
  return async (step, type, fields) => {
    const command = { type, commandId: flow.id(`ask-${step.replaceAll(" ", "-")}`), ...fields };
    const exit = await flow.client.request("orchestration.dispatchCommand", command);
    record(step, exit._tag === "Success" ? "accepted" : exit);
    return exit._tag === "Success";
  };
}

const attachmentsFlow = threadFlow("thread-attachments", async (flow, record) => {
  const ask = asker(flow, record);
  const message = (name, attachments, fields = {}) => ({
    createdBy: "user",
    creationSource: "web",
    messageId: flow.id(name),
    text: `Text of ${name}`,
    attachments,
    dispatchMode: { type: "start_immediately" },
    ...fields,
  });

  const thread = await flow.thread("a", QUESTION);
  const image = await upload(flow, "dot.png", PNG, { type: "image", mimeType: "image/png" });
  const notes = await upload(flow, "notes.txt", Buffer.from("Some notes"));
  const sent = [image, notes];
  await thread.send("first", {
    text: "See ![dot.png](t3-context://v1/image/image_0)",
    attachments: sent,
    context: contextOf(sent),
  });
  await thread.pending();

  const survey = await upload(flow, "survey.ipynb", NOTEBOOK, {
    mimeType: "application/x-ipynb+json",
  });
  await thread.queue("second", { modelSelection: ANSWERS, attachments: [survey, notes] });
  const second = await thread.runOf("second");
  record("files with a queued message", threadFiles(flow));
  const { messages } = await thread.projection();
  const [kept, dropped] = messages.find(({ id }) => id === flow.id("second")).attachments;
  const added = await upload(flow, "added.txt", Buffer.from("Added by the edit"));
  await thread.command("queued-run.edit", "edit", {
    runId: second.id,
    text: "Edited",
    attachments: [kept, added],
    context: contextOf([kept, added]),
  });
  await thread.command("queued-run.edit", "edit-text", { runId: second.id, text: "Edited again" });
  await flow.quiet();
  record("files after an edit", threadFiles(flow));
  await ask("an edit that keeps a deleted file", "queued-run.edit", {
    threadId: thread.id,
    runId: second.id,
    text: "Edited",
    attachments: [
      kept,
      { ...dropped, id: dropped.id.replace(/[0-9a-f]{12}(?=-txt)/, "0".repeat(12)) },
    ],
  });
  await ask("a file nobody uploaded", "message.dispatch", {
    threadId: thread.id,
    ...message("refused", [
      { ...notes, id: `pending-${"0".repeat(8)}-0000-4000-8000-${"0".repeat(12)}-txt` },
    ]),
  });
  await ask("a file of another size", "message.dispatch", {
    threadId: thread.id,
    ...message("refused", [{ ...notes, sizeBytes: 3 }]),
  });
  await ask("one file twice", "message.dispatch", {
    threadId: thread.id,
    ...message("refused", [notes, notes]),
  });
  await ask("a file for no thread", "message.dispatch", {
    threadId: flow.id("nowhere"),
    ...message("refused", [notes]),
  });

  const request = await thread.pending();
  const item = await thread.until("the question", () =>
    [...thread.records.values()].find(
      (candidate) => candidate.requestId === request.id && candidate.questions !== undefined,
    ),
  );
  const answer = {
    requestId: request.id,
    answers: Object.fromEntries(item.questions.map(({ id, options }) => [id, options[0].label])),
    attachmentsByQuestionId: { [item.questions[0].id]: [notes, image] },
  };
  await thread.command("runtime-request.respond", "answer", answer);
  // The same again, as after a lost connection. Its copies are not needed.
  await thread.command("runtime-request.respond", "answer", answer);
  await thread.over("second");
  await flow.quiet();
  record("files at the end", threadFiles(flow));

  const launched = {
    commandId: flow.id("launch"),
    threadId: flow.id("launched"),
    projectId: flow.projectId,
    title: "launched",
    modelSelection: ANSWERS,
    initialMessage: {
      messageId: flow.id("launched-first"),
      text: "Hello",
      attachments: [notes],
      context: contextOf([notes]),
    },
  };
  const results = [await launchThread(flow.client, launched)];
  const root = await flow.openThread("launched");
  await root.over("launched-first");
  await flow.openAtRest(root);
  results.push(await launchThread(flow.client, launched));
  expectEqual(
    results.map(({ resumed }) => resumed),
    [false, true],
    "A launch with a file, twice",
  );
  const refusedLaunch = await flow.client.request("orchestration.launchThread", {
    creationSource: "web",
    runtimeMode: "full-access",
    interactionMode: "default",
    workspaceStrategy: { type: "root" },
    ...launched,
    commandId: flow.id("launch-refused"),
    threadId: flow.id("launch-refused"),
    projectId: flow.id("no-project"),
  });
  record("a launch with a file in no project", refusedLaunch);
  record("files of the launched thread", threadFiles(flow));
});

const forwardedFlow = threadFlow("thread-forwarded", async (flow, record) => {
  const ask = asker(flow, record);
  const profile = unwrapExit(
    await flow.client.request("agentProfiles.create", {
      name: "Reviewer",
      description: "Reads and says what it finds.",
      instructions: "Read only.",
    }),
    "agentProfiles.create",
  ).profile;

  const thread = await flow.thread("a", ANSWERS);
  const on = (step, type, fields = {}) => ask(step, type, { threadId: thread.id, ...fields });
  const send = (step, name, fields) =>
    on(step, "message.dispatch", {
      createdBy: "user",
      creationSource: "web",
      messageId: flow.id(name),
      text: `Text of ${name}`,
      attachments: [],
      dispatchMode: { type: "start_immediately" },
      ...fields,
    });

  await on("an agent profile", "thread.metadata.update", { agentProfileId: profile.id });
  await on("no such agent profile", "thread.metadata.update", { agentProfileId: "nobody" });
  await send("a message under a profile", "first");
  const first = await thread.over("first");
  await on("no agent profile", "thread.metadata.update", { agentProfileId: null });
  await on("a title with spaces around it", "thread.metadata.update", { title: "  Spaces  " });
  await send("a message with a wanted output", "output", {
    outputSchema: { type: "object", properties: { done: { type: "boolean" } } },
  });
  await thread.over("output");
  await send("a notification that is not the server's", "notified", {
    notification: {
      source: { kind: "background_command" },
      outcome: "completed",
      summary: "A command ended",
    },
  });
  await on("a delivery of no notification", "notification.delivery.accept", {
    messageId: flow.id("notified"),
  });
  await send("a compaction", "compact", { text: "/compact", idleCompaction: "onReturn" });
  await thread.until("the compaction", () => {
    const run = [...thread.records.values()].find(
      (candidate) => candidate.userMessageId === flow.id("compact"),
    );
    return run?.completedAt != null;
  });
  await send("a message of no guest", "guest", { guestMessageId: "nobody" });
  await flow.quiet();

  await send("a message that waits for its folder", "deferred", {
    dispatchMode: { type: "defer_start", workspaceStrategy: { type: "root" } },
  });
  const deferred = await thread.runOf("deferred");
  await on("progress", "prepared-run.progress", { runId: deferred.id, phase: "setup" });
  await on("a failed folder", "prepared-run.fail", {
    runId: deferred.id,
    failure: {
      class: "validation_error",
      message: "No folder",
      code: "workspace_preparation_failed",
      retryable: true,
    },
  });
  await thread.over("deferred", "failed");
  await on("a retry", "prepared-run.retry", { runId: deferred.id });
  await thread.until("the retried run", () => thread.records.get(deferred.id)?.status !== "failed");
  await thread.over("deferred");
  await on("a release of no run", "prepared-run.release", { runId: flow.id("nowhere") });
  await flow.quiet();

  const pullRequest = { host: "git.example.invalid", repository: "acme/app", number: 7 };
  const url = "https://git.example.invalid/acme/app/pull/7";
  await on("a linked pull request", "thread.pull-request.link", {
    ...pullRequest,
    url,
    source: "manual",
  });
  await on("a watched pull request", "thread.pull-request.watch", {
    ...pullRequest,
    watching: true,
  });
  await on("a pull request's state", "thread.pull-request-link.sync", {
    ...pullRequest,
    snapshot: {
      state: "open",
      title: "A change",
      headBranch: "change",
      baseBranch: "main",
      isDraft: false,
      updatedAt: null,
      syncedAt: "2026-01-01T00:00:00.000Z",
    },
    stack: null,
  });
  await on("a pull request no longer watched", "thread.pull-request.watch", {
    ...pullRequest,
    watching: false,
  });
  await on("an unlinked pull request", "thread.pull-request.unlink", pullRequest);
  await on("the branch's pull request", "thread.pull-request.sync", {
    projectId: flow.projectId,
    snapshotSequence: 0,
    expected: {
      workspaceRoot: flow.workspace,
      branch: null,
      worktreePath: null,
      linkedPullRequest: null,
      branchPullRequest: null,
    },
    branchPullRequest: null,
  });
  await on("the old way to link a pull request", "thread.metadata.update", {
    linkedPullRequest: { projectId: flow.projectId, repository: "acme/app", number: 8, url },
  });
  const issue = { tracker: "github", host: "git.example.invalid", scope: "acme/app", key: "9" };
  await on("a linked issue", "thread.issue.link", {
    ...issue,
    projectId: flow.projectId,
    url: "https://git.example.invalid/acme/app/issues/9",
    displayKey: "#9",
    title: "A problem",
    source: "manual",
  });
  await on("an unlinked issue", "thread.issue.unlink", issue);

  await on("no wait for a limit", "thread.metadata.update", { limitRecovery: null });
  await on("a wait for no limit", "thread.metadata.update", {
    limitRecovery: { runId: first.id, resetAt: "2030-01-01T00:00:00.000Z", autoResume: true },
  });
  await on("a title nobody asked for", "thread.title.regeneration.complete", {
    requestId: flow.id("nowhere"),
    title: "Wrong",
  });
  await on("no guest link", "thread.guest-share.close");
  await on("no guest message", "thread.guest-message.dismiss", { guestMessageId: "nobody" });

  const parent = await flow.thread("parent", QUESTION);
  await parent.send("delegates");
  await parent.pending();
  const run = await parent.runOf("delegates");
  const ofRun = { parentThreadId: parent.id, parentRunId: run.id, parentNodeId: run.rootNodeId };
  await ask("a delegated task", "delegated_task.request", {
    createdBy: "agent",
    creationSource: "mcp",
    ...ofRun,
    task: "Look at it",
    modelSelection: ANSWERS,
    runtimeMode: "full-access",
    interactionMode: "default",
  });
  const task = await parent.until("the task", () =>
    [...parent.records.values()].find((record) => record.childThreadId !== undefined),
  );
  const child = await flow.openThread("child", task.childThreadId);
  await child.until("the end of the task", () =>
    [...child.records.values()].some((record) => record.checkpointId != null),
  );
  await flow.openAtRest(child);
  const ofTask = { parentThreadId: parent.id, taskId: task.id };
  await ask("when a task wakes its parent", "delegated_task.wake-policy", {
    ...ofTask,
    completionWake: "always",
  });
  await parent.until("the wake", () =>
    [...parent.records.values()].some((record) => record.ordinal === 2 && record.userMessageId),
  );
  await ask("a result that was read", "delegated_task.completion-delivery.acknowledge", {
    ...ofTask,
    observedByRunId: run.id,
  });
  await ask("a result nobody wants", "delegated_task.completion-delivery.dispose", ofTask);
  const other = await flow.thread("b", ANSWERS);
  await ask("a thread made by an agent", "thread.created.record", {
    ...ofRun,
    targetThreadId: other.id,
    targetRunId: null,
  });
  await parent.answer("answer");
  await parent.over("delegates");

  await ask("a fork", "thread.fork", {
    createdBy: "user",
    creationSource: "web",
    sourceThreadId: thread.id,
    targetThreadId: flow.id("fork"),
    sourcePoint: { type: "run", runId: first.id },
  });
  const fork = await flow.openThread("fork");
  await fork.send("in-fork");
  await fork.over("in-fork");
  const merge = { createdBy: "user", creationSource: "web", targetThreadId: thread.id };
  await ask("a merge of a fork", "thread.merge_back", {
    ...merge,
    sourceThreadId: fork.id,
    sourcePoint: { type: "latest_stable" },
  });
  await ask("a merge of another thread", "thread.merge_back", {
    ...merge,
    sourceThreadId: other.id,
    sourcePoint: { type: "latest_stable" },
  });
  await send("a message after the merge", "merged");
  await thread.over("merged");

  await flow.quiet();
  await on("a thread left alone", "thread.auto-settle", {
    snapshotAt: new Date(Date.now() + 1000).toISOString(),
  });
  await on("a thread that changed since", "thread.auto-settle", {
    snapshotAt: "2026-01-01T00:00:00.000Z",
  });

  const launched = await launchThread(flow.client, {
    commandId: flow.id("launch"),
    threadId: flow.id("profiled"),
    projectId: flow.projectId,
    title: "profiled",
    modelSelection: ANSWERS,
    agentProfileId: profile.id,
    initialMessage: { messageId: flow.id("profiled-first"), text: "Hello", attachments: [] },
  });
  let profiled = await flow.openThread("profiled");
  await profiled.over("profiled-first");
  profiled = await flow.openAtRest(profiled);
  record("a launch with a profile", launched.projection.thread.agentProfileId === profile.id);

  await ask("a new folder with a message", "thread.metadata.update", {
    threadId: profiled.id,
    worktreePath: flow.workspace,
    continuation: { messageId: flow.id("continued"), text: "Go on there" },
  });
  await profiled.over("continued");

  const library = `${flow.workspace}-lib`;
  makeGitRepository(library);
  await flow.mutate("project.update", { trackedFolders: [{ path: library, name: "lib" }] });
  await launchThread(flow.client, {
    commandId: flow.id("launch-repositories"),
    threadId: flow.id("repositories"),
    projectId: flow.projectId,
    title: "repositories",
    modelSelection: ANSWERS,
    workspaceStrategy: {
      type: "worktree",
      baseRef: "main",
      branch: "both",
      repositories: [{ path: library }],
    },
    initialMessage: { messageId: flow.id("repositories-first"), text: "Hello", attachments: [] },
  });
  const repositories = await flow.openThread("repositories");
  await repositories.over("repositories-first");
  await flow.openAtRest(repositories);
  const { thread: withLibrary } = await repositories.projection();
  record("a worktree with its library", [
    NodeFS.existsSync(NodePath.join(withLibrary.worktreePath, ".git")),
    withLibrary.worktreePath !== flow.workspace,
  ]);
});

export const forwardedFlows = [attachmentsFlow, forwardedFlow];
