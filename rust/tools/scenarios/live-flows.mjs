/**
 * What a server tells without being asked again: the output of a running command, the prompt that
 * an agent suggests, and a branch that changed under its threads.
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { INSTANCE, isolate, MODEL } from "./codex-flow.mjs";
import { createProject, getProjection, launchThread, makeIds, waitForRun } from "./flows.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import { ANSWERS, expect, expectEqual, threadFlow } from "./thread-flows.mjs";

const WAIT_MS = 60_000;

async function until(what, find) {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    const found = await find();
    if (found) return found;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await sleep(20);
  }
}

/** A subscription and what it said so far. */
function follow(client, tag, payload) {
  const followed = { items: [], exit: undefined };
  const subscription = client.stream(
    tag,
    payload,
    (item) => followed.items.push(item),
    (exit) => {
      followed.exit = exit;
    },
  );
  followed.stop = () => subscription.interrupt();
  followed.until = (what, isDone) =>
    until(`${what}, after ${tag} said ${JSON.stringify(followed.items)}`, () => {
      expect(followed.exit === undefined || isDone(followed), `${tag} ended`, followed);
      return isDone(followed);
    });
  return followed;
}

/** A thread of a scenario Codex on a server of its own, which starts with `text`. */
function codexThread(name, settings, text, run) {
  return {
    name,
    threads: true,
    async run({ startPeer, repoRoot }, record) {
      const ids = makeIds();
      const { threadId } = ids;
      let codex;
      const server = await startPeer({
        prepare(folder) {
          codex = isolate(folder, repoRoot);
          return {
            env: codex.env,
            settings: {
              projectSettingsFolded: true,
              defaultModelSelection: MODEL,
              ...settings,
              providerInstances: {
                [INSTANCE]: {
                  driver: "codex",
                  displayName: "Scenario Codex",
                  enabled: true,
                  config: { binaryPath: codex.program, homePath: codex.codexHome },
                },
              },
            },
          };
        },
      });
      const { client } = server;
      try {
        const workspace = makeGitRepository(NodePath.join(server.tmp, `workspace-${name}`));
        await createProject(client, ids, workspace, name);
        await launchThread(client, {
          commandId: ids.launchCommandId,
          threadId,
          projectId: ids.projectId,
          title: name,
          modelSelection: MODEL,
          runtimeMode: "full-access",
          initialMessage: { messageId: ids.firstMessageId, text, attachments: [] },
        });
        await run({ client, codex, threadId }, record);
        codex.check();
      } finally {
        await server.stop();
      }
    },
  };
}

const over = async (client, threadId, ordinal) => {
  const { status } = await waitForRun(client, threadId, ordinal);
  expectEqual(status, "completed", `Run ${ordinal}`);
};

export const liveFlows = [
  codexThread("codex-output", {}, "Please stream", async ({ client, codex, threadId }, record) => {
    const { id: itemId } = await until("the command", async () => {
      const { turnItems } = await getProjection(client, threadId);
      return turnItems.find((item) => item.input === "make");
    });
    const output = () =>
      follow(client, "orchestration.subscribeCommandOutput", { threadId, itemId });
    const said = ({ items }) => items.map(({ text }) => text).join("");
    const release = (name) => NodeFS.writeFileSync(NodePath.join(codex.root, name), "");

    // How much was printed when this one began depends on the clock, so only the next is compared.
    const first = output();
    await first.until("the first output", (followed) => said(followed).includes("10%"));
    const second = output();
    await second.until("what was printed before", ({ items }) => items.length > 0);
    release("print");
    await second.until("the next output", (followed) => said(followed).includes("done"));
    expect(second.exit === undefined, "The output goes on while the command runs", second.exit);
    release("end");
    const isOver = ({ items }) => items.at(-1)?.running === false;
    await first.until("the end", isOver);
    await second.until("the end", isOver);
    record("the output from the middle", second.items);
    record("the last of it from the start", first.items.at(-1));
    const whole = "\u001b[0;32mbuilding\u001b[0m\n100%\ndone\n";
    expectEqual(second.items.at(-1).text, whole, "The whole output");
    await over(client, threadId, 1);
    const late = output();
    await late.until("the output afterwards", ({ exit }) => exit !== undefined);
    record("the output afterwards", { items: late.items, exit: late.exit });
  }),
  codexThread(
    "codex-suggestions",
    { promptSuggestionsEnabled: true },
    "Say hello",
    async ({ client, codex, threadId }, record) => {
      const suggestions = () =>
        follow(client, "orchestration.subscribePromptSuggestion", { threadId });
      const samples = () => codex.log().filter(({ method }) => method === "thread/sample").length;
      const suggestsAfter = (turn) => (followed) =>
        followed.items.at(-1)?.text === `Go on after turn ${turn}`;

      await over(client, threadId, 1);
      const followed = suggestions();
      await followed.until("the first suggestion", suggestsAfter(1));
      for (const ordinal of [2, 3]) {
        const dispatched = await client.request("orchestration.dispatchCommand", {
          type: "message.dispatch",
          createdBy: "user",
          creationSource: "web",
          commandId: `suggestions-send-${ordinal}`,
          threadId,
          messageId: `suggestions-message-${ordinal}`,
          text: "Say hello again",
          attachments: [],
          modelSelection: MODEL,
          dispatchMode: { type: "start_immediately" },
        });
        unwrapExit(dispatched, "message.dispatch");
        await over(client, threadId, ordinal);
        await until(`sample ${ordinal}`, () => samples() === ordinal);
      }
      await followed.until("the last suggestion", suggestsAfter(3));
      // The first subscription may begin before the first suggestion, which is null then.
      record(
        "the suggestions",
        followed.items.filter((suggestion) => suggestion !== null),
      );
      const late = suggestions();
      await late.until("the suggestion for a second client", ({ items }) => items.length > 0);
      record("the suggestion for a second client", late.items);
      const { runs } = await getProjection(client, threadId);
      expectEqual(
        followed.items.filter((suggestion) => suggestion !== null).map(({ runId }) => runId),
        [1, 3].map((ordinal) => runs.find((run) => run.ordinal === ordinal).id),
        "The runs with a suggestion",
      );
    },
  ),
  threadFlow("thread-branch-sync", async (flow) => {
    const worktreePath = `${flow.workspace}-worktree`;
    const add = ["worktree", "add", "--quiet", "-b", "before", worktreePath];
    NodeChildProcess.execFileSync("git", add, { cwd: flow.workspace });
    const place = { branch: "before", worktreePath };
    const threads = [
      await flow.thread("a", ANSWERS, place),
      await flow.thread("b", ANSWERS, place),
    ];
    const root = await flow.thread("root", ANSWERS, { branch: "main" });
    // The second change also gives a repeated reaction to the first one time to show.
    for (const [method, payload] of [
      ["vcs.createRef", { refName: "after", startPoint: "before", switchRef: true }],
      ["vcs.switchRef", { refName: "before" }],
    ]) {
      const switched = await flow.client.request(method, { cwd: worktreePath, ...payload });
      unwrapExit(switched, method);
      for (const thread of threads) {
        await thread.until(`the branch ${payload.refName}`, () => {
          return thread.records.get(thread.id)?.branch === payload.refName;
        });
      }
    }
    const branches = threads.map(({ items }) =>
      items.flatMap(({ event }) =>
        event?.type === "thread.metadata-updated" ? [event.payload.branch] : [],
      ),
    );
    expectEqual(branches, Array(2).fill(["after", "before"]), "The branches of each thread");
    expectEqual((await root.projection()).thread.branch, "main", "The thread without a worktree");
  }),
];
