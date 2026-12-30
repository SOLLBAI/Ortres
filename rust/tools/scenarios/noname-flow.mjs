import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

import { createPathMask, sleep } from "./harness.mjs";
import { expectEqual, Flow } from "./thread-flows.mjs";

const NAME = "noname-turns";
const INSTANCE = "scenario-noname";
const MODEL = { instanceId: INSTANCE, model: "scenario/local" };

const readJson = async (request) => {
  let body = "";
  for await (const chunk of request) body += chunk;
  return JSON.parse(body);
};

/**
 * Stands in for a NoName server, which the user runs beside Ortres: its conversations outlive a
 * restart of Ortres. The client is the agent that Ortres starts from its own program.
 */
async function serveNoName() {
  const log = [];
  const turns = new Map();
  /** What ends the wait of a conversation: a decision, an answer or a stop. */
  const waiting = new Map();
  const turn = async ({ session_id: session, content, provider, model }, response) => {
    const number = (turns.get(session) ?? 0) + 1;
    turns.set(session, number);
    log.push({ call: "chat", session, model: `${provider}/${model}` });
    const send = (event) => response.write(`data: ${JSON.stringify(event)}\n\n`);
    const waits = () =>
      new Promise((resolve) => {
        waiting.set(session, resolve);
        response.once("close", () => resolve({ cancelled: true }));
      });
    const says = (text) =>
      send({ type: "content", delta: `${text} Turn ${number} of this session.` });
    const text = typeof content === "string" ? content : content[0].text;

    response.writeHead(200, { "content-type": "text/event-stream" });
    if (text.includes("Please wait")) {
      send({ type: "content", delta: "Waiting." });
      await waits();
      send({ type: "done", cancelled: true });
    } else if (text.includes("Please run")) {
      const call = { id: `call-${number}`, name: "run_command", args: { command: "echo hello" } };
      send({ type: "tool_call", ...call });
      send({ type: "approval", ...call });
      const { decision } = await waits();
      log.push({ session, decision });
      const ok = decision === "allow";
      send({ type: "tool_result", id: call.id, ok, output: ok ? "hello" : "Refused" });
      says(ok ? "The command ran." : "The command was refused.");
      send({ type: "done" });
    } else if (text.includes("Please ask")) {
      const options = [{ label: "Blue" }, { label: "Green" }];
      send({ type: "question", id: `ask-${number}`, question: "Which colour?", options });
      const { text: answer } = await waits();
      says(`You chose ${answer}.`);
      send({ type: "done" });
    } else if (text.includes("Please fail")) {
      send({ type: "done", failed: true, error: "The scenario fails." });
    } else {
      says("Hello.");
      send({ type: "done" });
    }
    response.end();
  };
  const server = NodeHttp.createServer(async (request, response) => {
    const { method, url, headers } = request;
    if (method === "GET") {
      const answers = {
        "/ui/health": { ok: true },
        "/ui/models": { providers: [{ id: "scenario", name: "Scenario", models: ["local"] }] },
      };
      if (answers[url] === undefined) log.push({ unknown: url });
      return response.end(JSON.stringify(answers[url] ?? {}));
    }
    const body = await readJson(request);
    if (headers["x-simplex-ui"] !== "1") log.push({ unknown: `${url} without its marker` });
    if (url === "/ui/chat") return turn(body, response);
    if (!["/ui/approve", "/ui/answer", "/ui/cancel"].includes(url)) log.push({ unknown: url });
    if (url === "/ui/cancel") log.push({ call: "cancel", session: body.session_id });
    waiting.get(body.session_id)?.(body);
    return response.end("{}");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    log,
    url: `http://127.0.0.1:${server.address().port}`,
    close() {
      server.closeAllConnections();
      server.close();
    },
  };
}

/** Keeps the user's own programs out, whose folders are in the user's home. */
function emptyHome(tmp) {
  const home = NodePath.join(tmp, "user");
  // Without it PowerShell keeps its cache in the working directory.
  NodeFS.mkdirSync(NodePath.join(home, "AppData", "Local"), { recursive: true });
  return { HOME: home, USERPROFILE: home };
}

/**
 * One conversation with NoName: a message, a command that is approved, one that is refused, a
 * question, a stop, a turn that fails, messages after a restart, and a restart in a running turn.
 */
export const noNameFlow = {
  name: NAME,
  // Node keeps the threads of a server on which a NoName instance is on.
  nodeKeepsThreads: true,
  async run({ startPeer }, record) {
    const noName = await serveNoName();
    const start = (extra) =>
      startPeer({
        ...extra,
        prepare: (tmp) => ({
          env: {
            ...emptyHome(tmp),
            // Both servers store states that come at once as one, so what is stored would depend
            // on the clock.
            ORTRES_PROVIDER_COMMIT_BATCHING: "false",
          },
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: MODEL,
            providerInstances: {
              [INSTANCE]: {
                driver: "noname",
                displayName: "Scenario NoName",
                enabled: true,
                config: { serverUrl: noName.url },
              },
            },
          },
        }),
      });
    let backend;
    let flow;
    try {
      backend = await start();
      const maskPaths = createPathMask([
        ["TMP", backend.tmp],
        ["HOME", backend.home],
      ]);
      const context = {
        backend,
        client: backend.client,
        home: backend.home,
        // The agent draws the id of the conversation, and it is no UUID.
        maskPaths: (text) =>
          maskPaths(text).replaceAll(noName.log[0]?.session ?? "", "<CONVERSATION>"),
        async restart() {
          const { tmp, token } = backend;
          await backend.stop({ keep: true });
          backend = await start({ tmp, token });
          Object.assign(context, { backend, client: backend.client });
        },
      };
      flow = new Flow(NAME, context);
      await flow.open();
      const thread = await flow.thread("a", MODEL, { runtimeMode: "approval-required" });
      let sent = 0;
      const turn = async (message, text, status, during) => {
        sent += 1;
        await thread.send(message, { text });
        await during?.();
        await thread.over(message, status);
        await flow.quiet();
      };
      const said = async (text) => {
        const last = (await thread.said()).at(-1);
        expectEqual(last, `assistant: ${text} Turn ${sent} of this session.`, "The answer");
      };
      /** The run counts as running before NoName has the turn. */
      const begun = async (message) => {
        const { id } = await thread.runOf(message);
        const deadline = Date.now() + 60_000;
        for (;;) {
          const { messages } = await thread.projection();
          if (messages.some((one) => one.runId === id && one.text === "Waiting.")) return id;
          if (Date.now() > deadline) throw new Error("NoName did not begin to wait");
          await sleep(50);
        }
      };

      await turn("hello", "Say hello", "completed");
      await said("Hello.");
      await turn("run", "Please run the command", "completed", () =>
        thread.decide("answer-run", "accept"),
      );
      await said("The command ran.");
      await turn("refused", "Please run it again", "completed", () =>
        thread.decide("answer-refused", "decline"),
      );
      await said("The command was refused.");
      await turn("ask", "Please ask me", "completed", () => thread.answer("answer-ask"));
      await said("You chose Blue.");
      await turn("wait", "Please wait", "interrupted", async () => {
        const runId = await begun("wait");
        await thread.command("run.interrupt", "stop", { runId });
      });
      await turn("fail", "Please fail", "failed");

      await flow.restart();
      await turn("after", "Say hello after the restart", "completed");
      await said("Hello.");

      sent += 1;
      await thread.send("cut", { text: "Please wait again" });
      await begun("cut");
      await flow.restart();
      await turn("end", "Say hello at the end", "completed");
      await said("Hello.");

      const { log } = noName;
      const wrong = log.filter(({ unknown }) => unknown !== undefined);
      expectEqual(wrong, [], "What NoName does not know");
      const chats = log.filter(({ call }) => call === "chat");
      if (chats.length !== sent || new Set(chats.map(({ session }) => session)).size !== 1) {
        throw new Error(`Not ${sent} turns in one conversation: ${JSON.stringify(chats)}`);
      }
      const decisions = log.flatMap(({ decision }) => (decision === undefined ? [] : [decision]));
      expectEqual(decisions, ["allow", "deny"], "The decisions that NoName heard");
      record(
        "native",
        chats.map(({ model }) => model),
      );
      await flow.compare(record);
    } finally {
      flow?.close();
      await backend?.stop();
      noName.close();
    }
  },
};
