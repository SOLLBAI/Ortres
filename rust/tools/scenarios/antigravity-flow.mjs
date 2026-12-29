import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { dispatch } from "./codex-flow.mjs";
import {
  createProject,
  getProjection,
  launchThread,
  makeIds,
  summarizeProjection,
  waitForPendingRequest,
  waitForThread,
} from "./flows.mjs";
import {
  createPathMask,
  makeGitRepository,
  sleep,
  TERMINAL_RUN_STATUSES,
  unwrapExit,
} from "./harness.mjs";
import { isolate } from "./provider-flows.mjs";

const NAME = "antigravity-turns";
const INSTANCE = "scenario-antigravity";
const MODEL = { instanceId: INSTANCE, model: "scenario-agy" };
const FAKE = "fake-antigravity.mjs";

/** A copy of Node named `agy`; see fake-antigravity.mjs. */
function makeProgram(root) {
  const folder = NodePath.join(root, "program");
  const program = NodePath.join(folder, `agy${NodePath.extname(process.execPath)}`);
  NodeFS.mkdirSync(folder, { recursive: true });
  try {
    NodeFS.linkSync(process.execPath, program);
  } catch {
    NodeFS.copyFileSync(process.execPath, program);
    NodeFS.chmodSync(program, 0o755);
  }
  return program;
}

function prepareAgent(tmp, repoRoot) {
  const fake = isolate(tmp, repoRoot, { program: "agy", script: FAKE, kind: "antigravity" });
  const root = NodePath.join(tmp, "agent");
  const script = NodeURL.pathToFileURL(NodePath.join(repoRoot, "rust/tools/scenarios", FAKE));
  const environment = Object.entries({
    SCENARIO_ANTIGRAVITY_ROOT: root,
    NODE_OPTIONS: `--import ${script}`,
  }).map(([name, value]) => ({ name, value, sensitive: false }));
  return { ...fake, instance: { config: { binaryPath: makeProgram(root) }, environment } };
}

async function until(what, read) {
  const deadline = Date.now() + 120_000;
  for (;;) {
    const value = await read();
    if (value !== undefined && value !== false) return value;
    if (Date.now() > deadline) throw new Error(`Timed out waiting for ${what}`);
    await sleep(50);
  }
}

/** Begins a sign-in, and gives what ends it with a code: here the name of the account. */
async function beginSignIn(client) {
  const ask = async (tag, payload) =>
    unwrapExit(await client.request(tag, { instanceId: INSTANCE, ...payload }), tag);
  let state;
  const { interrupt } = client.stream(
    "provider.auth.subscribe",
    { instanceId: INSTANCE },
    (next) => (state = next),
  );
  const { flowId } = await ask("provider.auth.start", {});
  const phase = (wanted) =>
    until(`the sign-in to be ${wanted}`, () => {
      if (state?.flowId !== flowId) return undefined;
      if (state.phase === "failed") throw new Error(`The sign-in failed: ${state.message}`);
      return state.phase === wanted;
    });
  await phase("waiting");
  return async (code) => {
    await ask("provider.auth.respond", {
      flowId,
      interactionId: state.interaction.id,
      response: { type: "credentials", values: { code } },
    });
    await phase("succeeded");
    interrupt();
    await until("the account", async () => {
      const { providers } = await ask("server.getConfig", {});
      const provider = providers.find((one) => one.instanceId === INSTANCE);
      return provider?.auth.status === "authenticated";
    });
  };
}

/**
 * One conversation with Antigravity under two accounts: a message before a sign-in, a command that
 * is approved, one that is refused, an edit that is shown before it is approved, a prompt that
 * fails, a stop, a message while another account signs in, and a message after a restart.
 */
export const antigravityFlow = {
  name: NAME,
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let fake;
    const start = (tmp) =>
      startPeer({
        tmp,
        prepare(folder) {
          fake ??= prepareAgent(folder, repoRoot);
          return {
            env: fake.env,
            settings: {
              projectSettingsFolded: true,
              defaultModelSelection: MODEL,
              providerInstances: {
                [INSTANCE]: {
                  driver: "antigravity",
                  displayName: "Scenario agent",
                  enabled: true,
                  ...fake.instance,
                },
              },
            },
          };
        },
      });

    let server = await start();
    const { threadId } = ids;
    let step = 100;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    const projection = () => getProjection(server.client, threadId);
    const send = (text) =>
      dispatch(server.client, {
        type: "message.dispatch",
        createdBy: "user",
        creationSource: "web",
        commandId: nextId(),
        threadId,
        messageId: nextId(),
        text,
        attachments: [],
        modelSelection: MODEL,
        dispatchMode: { type: "start_immediately" },
      });
    let ordinal = 1;
    const ended = async (status) => {
      const over = ordinal++;
      const run = await waitForThread(server.client, threadId, ({ runs }) =>
        runs.find(
          (one) =>
            one.ordinal === over &&
            TERMINAL_RUN_STATUSES.has(one.status) &&
            (one.status === "failed" || one.checkpointId !== null),
        ),
      );
      const { turnItems, messages } = await projection();
      const items = turnItems.filter((item) => item.runId === run.id);
      if (run.status !== status) {
        const last = JSON.stringify(items.at(-1));
        throw new Error(`Run ${over} is ${run.status}, not ${status}: ${last}`);
      }
      return {
        said: messages.findLast((message) => message.role === "assistant")?.text,
        errors: items.filter((item) => item.type === "error").map(({ failure }) => failure),
      };
    };
    const turn = async (text, status, said) => {
      await send(text);
      const end = await ended(status);
      if (said !== undefined && end.said !== said) {
        throw new Error(`"${text}" was answered with ${end.said}, not ${said}`);
      }
      return end;
    };
    // Each backend's second server has a folder of its own.
    const maskPaths = createPathMask([["AGENT_TMP", server.tmp]]);
    const FIELDS =
      "type status title input output exitCode fileName oldStr newStr diffStr changes requestKind prompt options";
    const itemsOf = async ({ turnItems }) => {
      const types = ["command_execution", "file_change", "approval_request"];
      const items = [];
      for (const { id, type } of turnItems) {
        if (!types.includes(type)) continue;
        // A projection leaves out the text of an edit.
        const tag = "orchestration.getTurnItem";
        const answer = await server.client.request(tag, { threadId, itemId: id });
        const { item } = unwrapExit(answer, tag);
        items.push(Object.fromEntries(FIELDS.split(" ").map((field) => [field, item[field]])));
      }
      return JSON.parse(maskPaths(JSON.stringify(items)));
    };
    const decide = async (name, decision) => {
      const pending = await waitForPendingRequest(server.client, threadId);
      record(`${NAME}.${name}`, {
        kind: pending.kind,
        responseCapability: pending.responseCapability,
        items: await itemsOf(await projection()),
      });
      await dispatch(server.client, {
        type: "runtime-request.respond",
        commandId: nextId(),
        threadId,
        requestId: pending.id,
        decision,
      });
    };

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-agent"));
      await createProject(server.client, ids, workspace, "Agent Project");
      await launchThread(server.client, {
        commandId: ids.launchCommandId,
        threadId,
        projectId: ids.projectId,
        title: "Agent thread",
        modelSelection: MODEL,
        runtimeMode: "approval-required",
        initialMessage: { messageId: ids.firstMessageId, text: "Say hello", attachments: [] },
      });
      record(`${NAME}.signedOut`, await ended("failed"));

      await (
        await beginSignIn(server.client)
      )("first-account");
      await turn("Say hello", "completed", "Hello. Turn 1 for first-account.");

      await send("Please run the command");
      await decide("command.accepted", "accept");
      await ended("completed");
      await send("Please run the command again");
      await decide("command.refused", "decline");
      await ended("completed");
      await send("Please edit the file");
      await decide("edit.preview", "accept");
      await ended("completed");

      record(`${NAME}.failed`, await turn("Please fail", "failed"));

      await send("Please wait");
      const waiting = await waitForThread(server.client, threadId, ({ runs }) =>
        runs.find((run) => run.ordinal === ordinal && run.status === "running"),
      );
      // The run counts as running before the agent has the turn; stop one that has begun.
      await until("the turn to stop", async () =>
        (await projection()).messages.some((message) => message.text === "Waiting."),
      );
      await dispatch(server.client, {
        type: "run.interrupt",
        commandId: nextId(),
        threadId,
        runId: waiting.id,
      });
      await ended("interrupted");

      const signIn = await beginSignIn(server.client);
      record(`${NAME}.duringSignIn`, await turn("Say hello", "failed"));
      await signIn("second-account");
      await turn("Say hello", "completed", "Hello. Turn 7 for second-account.");
      record(`${NAME}.beforeRestart`, summarizeProjection(await projection()));

      await server.stop({ keep: true });
      server = await start(server.tmp);
      await turn("Say hello again", "completed", "Hello. Turn 8 for second-account.");

      const last = await projection();
      record(`${NAME}.afterRestart`, summarizeProjection(last));
      record(
        `${NAME}.usage`,
        last.providerTurns.map(({ ordinal, status, tokenUsage, turnTokenUsage }) => ({
          ordinal,
          status,
          tokenUsage: tokenUsage && { ...tokenUsage, updatedAt: undefined },
          turnTokenUsage,
        })),
      );
      record(`${NAME}.items`, await itemsOf(last));

      const log = fake.log();
      const wrong = log.filter((entry) => entry.refused || entry.unknown);
      if (wrong.length > 0) {
        throw new Error(`The agent was asked for more than it knows: ${JSON.stringify(wrong)}`);
      }
      const prompts = log.filter(({ method }) => method === "session/prompt");
      const native = new Set(prompts.map((prompt) => prompt.session));
      if (prompts.length !== 8 || native.size !== 1) {
        throw new Error(`Not 8 turns in one native session: ${JSON.stringify(prompts)}`);
      }
      const decisions = log.flatMap(({ decision }) => (decision === undefined ? [] : [decision]));
      if (JSON.stringify(decisions) !== '["allow_once","reject_once","allow_once"]') {
        throw new Error(`The agent heard ${JSON.stringify(decisions)}`);
      }
      record(
        `${NAME}.native`,
        log
          .filter(({ method, session }) => method !== undefined && native.has(session))
          .map(({ method, configId, value }) => ({ method, configId, value })),
      );
    } finally {
      await server.stop();
    }
  },
};
