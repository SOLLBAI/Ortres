/**
 * What a user of Claude meets every day, each on a server of its own with `fake-claude.mjs`. They
 * compare the events and the stored rows of the threads, like the flows of `thread-flows.mjs`.
 */
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { isolate, MODEL } from "./claude-flow.mjs";
import { createPathMask, unwrapExit } from "./harness.mjs";
import { expect, expectEqual, Flow } from "./thread-flows.mjs";

/** A flow whose server knows Claude only. `prepare` may write into the server's home first. */
function claudeDailyFlow(name, run, prepare = () => {}) {
  return {
    name,
    threads: true,
    async run({ startPeer, repoRoot }, record) {
      let claude;
      const start = (extra = {}) =>
        startPeer({
          ...extra,
          prepare(folder) {
            claude ??= isolate(folder, repoRoot);
            prepare(NodePath.join(folder, "home"));
            return {
              env: claude.env,
              settings: {
                projectSettingsFolded: true,
                defaultModelSelection: MODEL,
                providerInstances: claude.providerInstances,
              },
            };
          },
        });
      let backend = await start();
      const context = {
        backend,
        client: backend.client,
        home: backend.home,
        maskPaths: createPathMask([
          ["TMP", backend.tmp],
          ["HOME", backend.home],
          ["USER_HOME", NodeOS.homedir()],
          ["REPO", repoRoot],
        ]),
        async restart({ nodeAlone }) {
          const { tmp, token } = backend;
          await backend.stop({ keep: true });
          backend = await start({ tmp, token, ...(nodeAlone ? { backend: "node" } : {}) });
          Object.assign(context, { backend, client: backend.client });
        },
      };
      const flow = new Flow(name, context);
      try {
        await flow.open();
        await run(flow, claude, record);
        await flow.compare(record);
        claude.check();
      } finally {
        flow.close();
        await backend.stop();
      }
    },
  };
}

/** The second run of `thread`, which Claude started by itself, once it is over. */
async function woken(thread, text) {
  const run = await thread.until("the end of the wake turn", () =>
    [...thread.records.values()].find(
      (one) => one.ordinal === 2 && one.userMessageId !== undefined && one.checkpointId,
    ),
  );
  expectEqual(run.status, "completed", "The wake turn");
  await thread.flow.quiet();
  expectEqual((await thread.said()).at(-1), `assistant: ${text}`, "What Claude said by itself");
}

const decisions = (claude) =>
  claude.log().flatMap((entry) => (entry.event === "decision" ? [entry.behavior] : []));

export const claudeDailyFlows = [
  claudeDailyFlow("claude-asks", async (flow, claude, record) => {
    const asks = await flow.thread("asks", MODEL);
    await asks.send("question", { text: "Please ask me" });
    const request = await asks.pending();
    const item = await asks.until("the questions", () =>
      [...asks.records.values()].find((one) => one.requestId === request.id && one.questions),
    );
    const [colour, sizes] = item.questions;
    await asks.command("runtime-request.respond", "answer", {
      requestId: request.id,
      answers: { [colour.id]: "Blue", [sizes.id]: ["Small", "Large"] },
    });
    await asks.over("question");
    const answer = 'Your answers: "Which colour?"="Blue", "Which sizes?"="Small, Large".';
    expectEqual((await asks.said()).at(-1), `assistant: ${answer}`, "What Claude was answered");

    const plans = await flow.thread("plans", MODEL, { interactionMode: "plan" });
    await plans.send("plan", { text: "Please plan it" });
    await plans.over("plan");
    const { plans: stored } = await plans.projection();
    const plan = stored.find((one) => one.kind === "proposed_plan");
    expect(plan !== undefined, "The proposed plan", stored);
    await plans.command("thread.interaction-mode.set", "leave-plan-mode", {
      interactionMode: "default",
    });
    await plans.send("approval", {
      text: `PLEASE IMPLEMENT THIS PLAN:\n${plan.markdown}`,
      sourcePlanRef: { threadId: plans.id, planId: plan.id },
    });
    await plans.over("approval");
    expectEqual((await plans.said()).at(-1), "assistant: The plan is carried out.", "The plan");

    const steered = await flow.thread("steered", MODEL);
    await steered.send("begin", { text: "Please work" });
    const run = await steered.runOf("begin");
    await steered.until("the tool call", () =>
      [...steered.records.values()].some((one) => one.type === "command_execution"),
    );
    await steered.send("steer", {
      text: "Say it in French",
      dispatchMode: { type: "steer_active", targetRunId: run.id },
    });
    await steered.over("begin");
    expectEqual(
      (await steered.said()).at(-1),
      "assistant: I heard: Say it in French",
      "The steered turn",
    );

    await flow.restart();
    await asks.send("after", { text: "Say hello" });
    await asks.over("after");
    expectEqual((await asks.said()).at(-1), "assistant: Hello. Turn 2 of this thread.", "Resumed");
    const turns = claude.log().filter((entry) => entry.event === "turn");
    record("native", {
      decisions: decisions(claude),
      turns: turns.map(({ turn, mode }) => ({ turn, mode })),
    });
  }),

  claudeDailyFlow("claude-tasks", async (flow, claude) => {
    const agents = await flow.thread("agents", MODEL);
    await agents.send("delegate", { text: "Please delegate it" });
    await agents.over("delegate");
    const { subagents } = await agents.projection();
    expectEqual(
      subagents.map(({ status }) => status),
      ["completed"],
      "The subagent",
    );

    const background = await flow.thread("background", MODEL);
    await background.send("start", { text: "Please do it in the background" });
    await background.over("start");
    await flow.quiet();
    NodeFS.writeFileSync(NodePath.join(claude.root, "end-task"), "");
    await woken(background, "The task is over.");
    await background.send("after", { text: "Say hello" });
    await background.over("after");
    await flow.restart();
  }),

  claudeDailyFlow("claude-workflow", async (flow, claude, record) => {
    const thread = await flow.thread("a", MODEL);
    await thread.send("start", { text: "Please start the workflow" });
    await thread.over("start");
    await flow.quiet();
    const stop = async (subagentId) =>
      flow.client.request("orchestration.stopWorkflow", { threadId: thread.id, subagentId });
    const workflow = await thread.until("the workflow", () =>
      [...thread.records.values()].find(
        (one) => one.workflow !== undefined && one.status === "running",
      ),
    );
    unwrapExit(await stop(workflow.id), "orchestration.stopWorkflow");
    await thread.until("the end of the workflow", () => {
      // The node of the workflow has the same id.
      const now = thread.records.get(workflow.id);
      return now.workflow !== undefined && now.status !== "running";
    });
    const again = await stop(workflow.id);
    expect(again._tag === "Failure", "A workflow that is over cannot be stopped", again);
    record("stopped again", again);
    await woken(thread, "The workflow is stopped.");
    await thread.send("after", { text: "Say hello" });
    await thread.over("after");
    const { subagents } = await thread.projection();
    expect(
      subagents.every(({ status }) => status !== "running"),
      "No part of the workflow still runs",
      subagents,
    );
    const stops = claude.log().filter((entry) => entry.subtype === "stop_task");
    expectEqual(stops.length, 1, "The stops that Claude was asked for");
  }),

  claudeDailyFlow(
    "claude-limits",
    async (flow, claude, record) => {
      const tools = await flow.thread("tools", MODEL, { runtimeMode: "approval-required" });
      for (const [name, decision] of [
        ["first", "accept"],
        ["second", "decline"],
      ]) {
        await tools.send(name, { text: "Please look up a greeting" });
        await tools.decide(`${name}-answer`, decision);
        await tools.over(name);
      }
      expectEqual(
        (await tools.said()).filter((text) => text.startsWith("assistant")),
        ["assistant: The library knows it.", "assistant: The library was not asked."],
        "The calls of the MCP server",
      );

      await tools.send("compact", { text: "/compact" });
      await tools.over("compact");
      const { turnItems } = await tools.projection();
      const compaction = turnItems.find((item) => item.type === "compaction");
      expectEqual(compaction?.status, "completed", "The compaction");

      const limited = await flow.thread("limited", MODEL);
      const asked = Date.now();
      await limited.send("limit", { text: "Reach the limit for an hour" });
      const run = await limited.over("limit", "failed");
      const failed = await limited.projection();
      const resetAt = JSON.stringify([run, failed]).match(/"resetAt":"([^"]+)"/)?.[1];
      const wait = Date.parse(resetAt) - asked;
      expect(wait > 3_590_000 && wait < 3_700_000, "The limit resets in an hour", resetAt);
      await limited.send("after", { text: "Say hello" });
      await limited.over("after");
      const servers = claude.log().filter((entry) => entry.event === "mcp servers");
      record("native", {
        decisions: decisions(claude),
        servers: [...new Set(servers.flatMap(({ names }) => names))].sort(),
      });
    },
    (home) => {
      const library = NodePath.join(home, "library");
      NodeFS.mkdirSync(library, { recursive: true });
      // Claude starts it, and the scenario Claude does not.
      const server = { command: "scenario-library", args: ["--stdio"] };
      NodeFS.writeFileSync(
        NodePath.join(library, "mcp.json"),
        JSON.stringify({ mcpServers: { library: server } }),
      );
    },
  ),
];
