import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { createPathMask, sleep, unwrapExit } from "./harness.mjs";
import { expectEqual, Flow } from "./thread-flows.mjs";

const ENDPOINT_VARIABLES =
  /^(KIRO|GROK|XAI|OPENCODE|FX|PI|OMP|AI_GATEWAY|CURSOR|MUSE|META|AGY|ANTIGRAVITY|GEMINI|GOOGLE)_/i;

function writeProgram(folder, name, script, args) {
  NodeFS.mkdirSync(folder, { recursive: true });
  const quoted = [script, ...args].map((arg) => `"${arg}"`).join(" ");
  if (NodePath.sep === "\\") {
    const program = NodePath.join(folder, `${name}.cmd`);
    NodeFS.writeFileSync(program, `@"${process.execPath}" ${quoted} %*\r\n`);
    return program;
  }
  const program = NodePath.join(folder, name);
  NodeFS.writeFileSync(program, `#!/bin/sh\nexec "${process.execPath}" ${quoted} "$@"\n`);
  NodeFS.chmodSync(program, 0o755);
  return program;
}

/**
 * Keeps the machine's own agent out: the user's home is an empty folder, no variable of the agent
 * is passed on, and the scenario program is the first of its name on PATH.
 */
export function isolate(
  tmp,
  repoRoot,
  { program: name, script, kind, variables, folder = "agent", bin = "bin" },
) {
  const root = NodePath.join(tmp, folder);
  const userHome = NodePath.join(tmp, "user");
  // Without it PowerShell keeps its cache in the working directory.
  NodeFS.mkdirSync(NodePath.join(userHome, "AppData", "Local"), { recursive: true });
  const program = writeProgram(
    NodePath.join(root, bin),
    name,
    NodePath.join(repoRoot, "rust/tools/scenarios", script),
    [kind, root],
  );
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
  const inherited = Object.keys(process.env).filter((key) => ENDPOINT_VARIABLES.test(key));
  const file = NodePath.join(root, "agent.ndjson");
  return {
    root,
    program,
    pathKey,
    env: {
      ...Object.fromEntries(inherited.map((key) => [key, ""])),
      HOME: userHome,
      USERPROFILE: userHome,
      [pathKey]: process.env[pathKey] ?? "",
      ...variables?.(root, repoRoot),
    },
    log: () =>
      NodeFS.existsSync(file)
        ? NodeFS.readFileSync(file, "utf8")
            .trim()
            .split("\n")
            .map((line) => JSON.parse(line))
        : [],
  };
}

async function allEnded(pids) {
  const running = () =>
    [...new Set(pids)].filter((pid) => {
      try {
        return process.kill(pid, 0);
      } catch {
        return false;
      }
    });
  const deadline = Date.now() + 10_000;
  while (running().length > 0) {
    if (Date.now() > deadline) throw new Error(`The agent outlived the server: ${running()}`);
    await sleep(100);
  }
}

/** Cursor's public API, as far as a status check reads it. */
async function serveCursorApi() {
  const answers = {
    "/v1/me": { apiKeyName: "scenario", createdAt: "2026-01-01T00:00:00.000Z" },
    "/v1/models": { items: [{ id: "scenario-cursor", displayName: "Scenario Cursor" }] },
  };
  const server = NodeHttp.createServer(({ url, headers }, response) => {
    const allowed = headers.authorization === "Bearer scenario-key";
    const answer = allowed ? answers[url] : { error: { message: "Wrong key" } };
    response.writeHead(allowed ? (answer === undefined ? 404 : 200) : 401, {
      "content-type": "application/json",
    });
    response.end(JSON.stringify(answer ?? {}));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    env: { CURSOR_BACKEND_URL: `http://127.0.0.1:${server.address().port}` },
    close: () => {
      server.closeAllConnections();
      server.close();
    },
  };
}

/** The id that Ortres gives a message for OpenCode 1.x. */
const OPENCODE_MESSAGE = /msg_[0-9a-f]{12}[0-9A-Za-z]{28}/g;

/** Starts the server with one or more scenario agents, and `instances` made of their programs. */
async function agentFlow(name, { agents, instances, serve }, { startPeer, repoRoot }, run) {
  let fakes;
  const api = await serve?.();
  const start = (extra = {}) =>
    startPeer({
      ...extra,
      prepare(folder) {
        fakes ??= agents.map((agent) => isolate(folder, repoRoot, agent));
        const [first] = fakes;
        const folders = fakes.map(({ program }) => NodePath.dirname(program));
        return {
          env: {
            ...Object.assign({}, ...fakes.map(({ env }) => env)),
            [first.pathKey]: [...folders, first.env[first.pathKey]].join(NodePath.delimiter),
            ...api?.env,
            // Both servers store states that come at once as one, so what is stored would depend
            // on the clock.
            ORTRES_PROVIDER_COMMIT_BATCHING: "false",
          },
          settings: {
            projectSettingsFolded: true,
            // fx and Muse ask hosts of their own for their newest version, and a run has no network.
            enableProviderUpdateChecks: false,
            ...instances(fakes),
          },
        };
      },
    });
  let backend = await start();
  const maskPaths = createPathMask([
    ["TMP", backend.tmp],
    ["HOME", backend.home],
    ["USER_HOME", NodeOS.homedir()],
    ["REPO", repoRoot],
  ]);
  const context = {
    backend,
    client: backend.client,
    home: backend.home,
    maskPaths: (text) => maskPaths(text).replace(OPENCODE_MESSAGE, "<MESSAGE>"),
    async restart() {
      const { tmp, token } = backend;
      await backend.stop({ keep: true });
      backend = await start({ tmp, token });
      Object.assign(context, { backend, client: backend.client });
    },
  };
  const flow = new Flow(name, context);
  try {
    await flow.open();
    await run(flow, fakes);
  } finally {
    flow.close();
    await backend.stop();
    api?.close();
  }
}

/** Nothing asked the agent for what it does not know. */
function expectKnown(log) {
  const wrong = log.filter((entry) => entry.refused || entry.unknown);
  if (wrong.length > 0) {
    throw new Error(`The agent was asked for more than it knows: ${JSON.stringify(wrong)}`);
  }
}

/**
 * The same conversation with every agent. One without `decisions` asks for no approval, one that
 * `asksAgain` does so after an approval for the session, and one that is `lostByCrash` starts no
 * turn after the agent's death until the server restarts.
 */
function turnsFlow({
  name,
  driver,
  model,
  agent,
  question,
  decisions,
  asksAgain = false,
  lostByCrash = false,
  crashStatus = "failed",
  lastingDecision = "acceptForSession",
  turnCalls,
  /** Reads the account's limits that the agent reports. */
  limits = false,
  /** No process of the agent may outlive a server. */
  endsWithServer = false,
  /** Its version decides how sessions are named, and a turn before the first check takes 1.x. */
  waitsForVersion = false,
  instance = ({ program }) => ({ config: { binaryPath: program } }),
  serve,
}) {
  const instanceId = `scenario-${name}`;
  const MODEL = { instanceId, model };
  return {
    name,
    threads: true,
    async run(peers, record) {
      const settings = {
        agents: [agent],
        serve,
        instances: ([fake]) => ({
          defaultModelSelection: MODEL,
          providerInstances: {
            [instanceId]: {
              driver,
              displayName: "Scenario agent",
              enabled: true,
              ...instance(fake),
            },
          },
        }),
      };
      await agentFlow(name, settings, peers, async (flow, [fake]) => {
        const thread = await flow.thread("a", MODEL, { runtimeMode: "approval-required" });
        let sent = 0;
        const turn = async (message, text, status, during) => {
          sent += 1;
          await thread.send(message, { text });
          if (during) await during();
          await thread.over(message, status);
          await flow.quiet();
        };
        const said = async (text) => {
          const last = (await thread.said()).at(-1);
          expectEqual(last, `assistant: ${text} Turn ${sent} of this session.`, "The answer");
        };
        /** The run counts as running before the agent has the turn. */
        const begun = async (message) => {
          const { id } = await thread.runOf(message);
          const deadline = Date.now() + 60_000;
          for (;;) {
            const { messages } = await thread.projection();
            if (messages.some((one) => one.runId === id && one.text === "Waiting.")) return id;
            if (Date.now() > deadline) throw new Error("The agent did not begin to wait");
            await sleep(50);
          }
        };
        const restart = async () => {
          const pids = fake.log().map(({ pid }) => pid);
          await flow.restart();
          if (endsWithServer) await allEnded(pids);
        };
        const decide = (message, decision) => () => thread.decide(`answer-${message}`, decision);

        if (waitsForVersion) await versionOf(flow.client, instanceId);
        await turn("hello", "Say hello", "completed");
        await turn(
          "run",
          "Please run the command",
          "completed",
          decisions && decide("run", "accept"),
        );
        if (decisions) {
          await turn(
            "refused",
            "Please run the command again",
            "completed",
            decide("refused", "decline"),
          );
          await said("The command was refused.");
          const lasting = "Please run the command in this session";
          await turn("lasting", lasting, "completed", decide("lasting", lastingDecision));
          const answers = asksAgain && decide("unasked", "accept");
          await turn("unasked", "Please run the command once more", "completed", answers);
          await said("The command ran.");
        }
        if (question) {
          await turn("ask", "Please ask me", "completed", async () => {
            const request = await thread.pending();
            const { questions } = await thread.until("the question", () =>
              [...thread.records.values()].find(
                (one) => one.requestId === request.id && one.questions,
              ),
            );
            await thread.command("runtime-request.respond", "answer", {
              requestId: request.id,
              answers: Object.fromEntries(questions.map((one) => [one.id, "Blue"])),
            });
          });
          await said("You chose Blue.");
        }
        await turn("wait", "Please wait", "interrupted", async () => {
          const runId = await begun("wait");
          await thread.command("run.interrupt", "stop", { runId });
        });

        await restart();
        await turn("after", "Say hello after the restart", "completed");
        await said("Hello.");
        await turn("fail", "Please fail", "failed");
        await turn("later", "Say hello after the error", "completed");
        await said("Hello.");
        await turn("crash", "Please crash", crashStatus);
        if (lostByCrash) {
          await turn("lost", "Say hello too early", "failed");
          sent -= 1;
          await flow.restart();
        }
        await turn("again", "Say hello after the exit", "completed");
        await said("Hello.");

        sent += 1;
        await thread.send("cut", { text: "Please wait again" });
        await begun("cut");
        await restart();
        await turn("end", "Say hello at the end", "completed");
        await said("Hello.");

        const log = fake.log();
        expectKnown(log);
        const turns = log.filter(({ method, call }) => turnCalls.includes(method ?? call));
        if (turns.length !== sent || new Set(turns.map((one) => one.session)).size !== 1) {
          throw new Error(`Not ${sent} turns in one native session: ${JSON.stringify(turns)}`);
        }
        const heard = log.flatMap(({ decision }) => (decision === undefined ? [] : [decision]));
        expectEqual(heard, decisions ?? [], "The decisions that the agent heard");
        const { session } = turns[0];
        record(
          "native",
          log.flatMap(({ method, call, configId, value, modelId, ...entry }) =>
            entry.session === session && (method ?? call) !== undefined
              ? [{ call: method ?? call, configId, value, modelId }]
              : [],
          ),
        );
        const { providerTurns } = await thread.projection();
        record(
          "usage",
          providerTurns.map(({ ordinal, status, tokenUsage, turnTokenUsage }) => ({
            ordinal,
            status,
            tokenUsage: tokenUsage && { ...tokenUsage, updatedAt: undefined },
            turnTokenUsage,
          })),
        );
        if (limits) {
          const deadline = Date.now() + 30_000;
          for (;;) {
            const config = unwrapExit(
              await flow.client.request("server.getConfig", {}),
              "server.getConfig",
            );
            const { auth, usageLimits } = config.providers.find(
              (provider) => provider.instanceId === instanceId,
            );
            if (usageLimits?.windows[0]?.usedPercent === sent) {
              record("limits", { label: auth.label, limits: usageLimits });
              break;
            }
            if (Date.now() > deadline) {
              throw new Error(`The limits did not arrive: ${JSON.stringify(usageLimits)}`);
            }
            await sleep(100);
          }
        }
        await flow.compare(record);
      });
    },
  };
}

/** A model server that says whether the gateway told it whose request it serves. */
async function serveModel(heard) {
  const server = NodeHttp.createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const answer = (status, value) => {
      response.writeHead(status, { "content-type": "application/json" });
      response.end(JSON.stringify(value));
    };
    if (request.headers.authorization !== "Bearer fake-scenario") return answer(401, {});
    if (request.url === "/v1/models") {
      return answer(200, { data: [{ id: "linked", owned_by: "vllm" }] });
    }
    if (request.url !== "/v1/chat/completions") return answer(404, {});
    // Not the server's own check of the model, which no session is behind.
    if (body.includes("Scenario OpenCode")) {
      heard.push({
        session: request.headers["x-proxy-session-id"] !== undefined,
        turn: request.headers["x-proxy-turn-id"] !== undefined,
      });
    }
    return answer(200, {
      choices: [{ message: { content: "Hello from the server." }, finish_reason: "stop" }],
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    baseUrl: `http://127.0.0.1:${server.address().port}/v1`,
    close: () => {
      server.closeAllConnections();
      server.close();
    },
  };
}

async function versionOf(client, instanceId) {
  const deadline = Date.now() + 30_000;
  for (;;) {
    const config = unwrapExit(await client.request("server.getConfig", {}), "server.getConfig");
    if (config.providers.find((one) => one.instanceId === instanceId)?.version) return;
    if (Date.now() > deadline) throw new Error("The agent's version never arrived");
    await sleep(50);
  }
}

/**
 * A model server is linked to an instance that has a thread open, and unlinked again. Each change
 * ends the agent's server: a thread that is `lostByChange` starts no turn after it, a new one does.
 * Only an agent that is `tracked` names its session to the gateway.
 */
function modelServerFlow(name, version, tracked, lostByChange) {
  const instanceId = `scenario-${name}`;
  const own = { instanceId, model: "scenario/scenario" };
  const linked = { instanceId, model: "t3-scenario/linked" };
  const instance = ({ program }) => ({
    driver: "opencode",
    displayName: "Scenario agent",
    enabled: true,
    config: { binaryPath: program },
  });
  return {
    name,
    threads: true,
    async run(peers, record) {
      const heard = [];
      const models = await serveModel(heard);
      const settings = {
        agents: [{ program: "opencode", script: "fake-opencode.mjs", kind: version }],
        instances: ([fake]) => ({
          defaultModelSelection: own,
          providerInstances: { [instanceId]: instance(fake) },
        }),
      };
      try {
        await agentFlow(name, settings, peers, async (flow, [fake]) => {
          const call = async (method, payload) =>
            unwrapExit(await flow.client.request(method, payload), method);
          const offers = async (model, wanted) => {
            const deadline = Date.now() + 60_000;
            for (;;) {
              const { providers } = await call("server.getConfig", {});
              const found = providers.find((one) => one.instanceId === instanceId);
              if (found?.models.some(({ slug }) => slug === model) === wanted) return;
              if (Date.now() > deadline) {
                throw new Error(`Wrong models after the change: ${JSON.stringify(found)}`);
              }
              await sleep(200);
            }
          };
          await versionOf(flow.client, instanceId);
          let thread = await flow.thread("a", own);
          let turns = 0;
          const followed = () => fake.log().filter(({ follows }) => follows).length;
          /** Changes the instance and waits until the thread that is open follows the new server. */
          const change = async (provider, offered) => {
            const before = followed();
            await call("server.updateSettings", {
              patch: { providerInstances: { [instanceId]: provider } },
            });
            await offers(linked.model, offered);
            const deadline = Date.now() + 60_000;
            while (!lostByChange && followed() === before) {
              if (Date.now() > deadline) throw new Error("The thread did not find the new server");
              await sleep(50);
            }
          };
          const says = async (message, modelSelection, text) => {
            await thread.send(message, { text: "Say hello", modelSelection });
            await thread.over(message);
            await flow.quiet();
            turns += 1;
            const answer = `assistant: ${text} Turn ${turns} of this session.`;
            expectEqual((await thread.said()).at(-1), answer, `After ${message}`);
          };
          const loses = async (message, modelSelection, next) => {
            if (!lostByChange) return;
            await thread.send(message, { text: "Say hello too early", modelSelection });
            await thread.over(message, "failed");
            await flow.quiet();
            thread = await flow.thread(next, modelSelection);
            turns = 0;
          };
          await says("own", own, "Hello.");

          const server = {
            displayName: "Scenario",
            baseUrl: models.baseUrl,
            apiKey: "fake-scenario",
            enabled: true,
          };
          await call("server.updateSettings", {
            patch: { inferenceServers: { scenario: server } },
          });
          await call("server.refreshInferenceServers", { id: "scenario" });
          const link = { ...instance(fake), inferenceServerId: "scenario" };
          await change(link, true);
          await loses("early", linked, "b");
          await says("linked", linked, "Hello from the server.");
          await says("more", linked, "Hello from the server.");

          await change(instance(fake), false);
          await loses("late", own, "c");
          await says("unlinked", own, "Hello.");

          expectKnown(fake.log());
          const whose = { session: tracked, turn: tracked };
          expectEqual(heard, [whose, whose], "What the model server heard");
          record("requests", heard);
          await flow.compare(record);
        });
      } finally {
        models.close();
      }
    },
  };
}

/**
 * A message that is sent while an update replaces the agent's program waits for the update. Kiro
 * and Cursor have no update in Ortres.
 */
const updatesFlow = {
  name: "provider-updates",
  threads: true,
  async run(peers, record) {
    const updated = [
      ["opencode", "fake-opencode.mjs", "1", "opencode-ai", "POST /session/:session/prompt_async"],
      ["pi", "fake-pi.mjs", "pi", "@earendil-works/pi-coding-agent", "prompt"],
      ["omp", "fake-pi.mjs", "omp", "@oh-my-pi/pi-coding-agent", "prompt"],
    ].map(([driver, script, kind, npmPackage, turnCall]) => ({
      driver,
      npmPackage,
      turnCall,
      selection: { instanceId: `scenario-${driver}`, model: "scenario/scenario" },
      // Where bun keeps its programs, so that bun updates them.
      agent: { program: driver, script, kind, folder: `agent-${driver}`, bin: ".bun/bin" },
    }));
    const settings = {
      agents: [
        ...updated.map(({ agent }) => agent),
        { program: "bun", script: "fake-bun.mjs", kind: "bun", folder: "bun" },
      ],
      instances: (fakes) => ({
        enableProviderUpdateChecks: true,
        defaultModelSelection: updated[0].selection,
        providerInstances: Object.fromEntries(
          updated.map(({ driver, selection }, index) => [
            selection.instanceId,
            {
              driver,
              displayName: driver,
              enabled: true,
              config: { binaryPath: fakes[index].program },
            },
          ]),
        ),
      }),
    };
    await agentFlow("provider-updates", settings, peers, async (flow, fakes) => {
      const bun = fakes.at(-1);
      const updates = () =>
        bun
          .log()
          .filter(({ args }) => args?.[0] === "i")
          .map(({ args }) => args.at(-1));
      for (const [index, one] of updated.entries()) {
        const { driver, npmPackage, turnCall, selection } = one;
        const release = NodePath.join(bun.root, "release");
        NodeFS.rmSync(release, { force: true });
        const thread = await flow.thread(driver, selection);
        const { instanceId } = selection;
        const update = flow.client.request("server.updateProvider", {
          provider: driver,
          instanceId,
        });
        const deadline = Date.now() + 60_000;
        while (updates().length <= index) {
          if (Date.now() > deadline) throw new Error(`No update of ${driver} began`);
          await sleep(50);
        }
        expectEqual(updates().at(-1), `${npmPackage}@latest`, "What bun was asked to update");
        const turns = () =>
          fakes[index].log().filter(({ method, call }) => (method ?? call) === turnCall).length;
        await thread.send(driver, { text: "Say hello" });
        await thread.runOf(driver);
        await sleep(2_000);
        expectEqual(turns(), 0, `Turns of ${driver} during its update`);
        NodeFS.writeFileSync(release, "");
        await thread.over(driver);
        await flow.quiet();
        expectEqual(turns(), 1, `Turns of ${driver} after its update`);
        const { providers } = unwrapExit(await update, "server.updateProvider");
        const { updateState } = providers.find((provider) => provider.instanceId === instanceId);
        record(`update ${driver}`, { status: updateState.status, message: updateState.message });
        expectKnown(fakes[index].log());
      }
      await flow.compare(record);
    });
  },
};

const openCode = (name, version, turnCall, decisions, crash) =>
  turnsFlow({
    name,
    driver: "opencode",
    model: "scenario/scenario",
    agent: { program: "opencode", script: "fake-opencode.mjs", kind: version },
    question: true,
    decisions,
    waitsForVersion: true,
    ...crash,
    turnCalls: [turnCall],
  });

const pi = (kind) =>
  turnsFlow({
    name: `${kind}-turns`,
    driver: kind,
    model: "scenario/scenario",
    agent: { program: kind, script: "fake-pi.mjs", kind },
    question: true,
    // Ortres gives the last answer itself.
    decisions: ["accept", "decline", "accept", "accept"],
    turnCalls: ["prompt"],
  });

export const providerFlows = [
  openCode(
    "opencode-turns",
    "1",
    "POST /session/:session/prompt_async",
    ["once", "reject", "always"],
    { lostByCrash: true },
  ),
  openCode(
    "opencode2-turns",
    "2",
    "POST /api/session/:session/prompt",
    ["once", "reject", "once"],
    { crashStatus: "interrupted" },
  ),
  turnsFlow({
    name: "kiro-turns",
    driver: "kiro",
    model: "scenario-kiro",
    agent: { program: "kiro-cli", script: "fake-acp-providers.mjs", kind: "kiro" },
    question: false,
    decisions: ["allow_once", "reject_once", "allow_once", "allow_once"],
    asksAgain: true,
    turnCalls: ["session/prompt"],
  }),
  turnsFlow({
    name: "grok-turns",
    driver: "grok",
    model: "scenario-grok",
    agent: { program: "grok", script: "fake-acp-providers.mjs", kind: "grok" },
    question: true,
    decisions: ["allow_once", "reject_once", "allow_once", "allow_once"],
    asksAgain: true,
    turnCalls: ["session/prompt"],
  }),
  turnsFlow({
    name: "fx-turns",
    driver: "fx",
    model: "gateway:scenario-fx",
    agent: { program: "fx", script: "fake-acp-providers.mjs", kind: "fx" },
    question: false,
    decisions: ["allow_once", "reject_once", "allow_always"],
    turnCalls: ["session/prompt"],
  }),
  pi("pi"),
  pi("omp"),
  turnsFlow({
    name: "muse-turns",
    driver: "muse",
    model: "scenario-muse",
    agent: { program: "muse", script: "fake-muse.mjs", kind: "muse" },
    question: true,
    // Muse was never recorded to offer an approval for the session, only one for the workspace.
    decisions: ["allow_once", "abort", "allow_local_prefix"],
    lastingDecision: "acceptAlways",
    turnCalls: ["turn/start"],
    limits: true,
    endsWithServer: true,
  }),
  turnsFlow({
    name: "cursor-turns",
    driver: "cursor",
    model: "scenario-cursor",
    // Cursor has no program: its SDK is a module, which the servers and the worker load.
    agent: {
      program: "cursor-agent",
      script: "fake-cursor.cjs",
      kind: "cursor",
      variables: (root, repoRoot) => ({
        SCENARIO_CURSOR_ROOT: root,
        NODE_OPTIONS: `--require "${NodePath.join(repoRoot, "rust/tools/scenarios/fake-cursor.cjs").replaceAll("\\", "/")}"`,
      }),
    },
    question: false,
    turnCalls: ["send"],
    instance: () => ({
      // Not Cursor's own endpoint, so that nothing asks for the account's limits.
      config: { apiEndpoint: "http://127.0.0.1:9" },
      environment: [{ name: "CURSOR_API_KEY", value: "scenario-key", sensitive: false }],
    }),
    serve: serveCursorApi,
  }),
  modelServerFlow("opencode-model-server", "1", false, true),
  modelServerFlow("opencode2-model-server", "2", true, false),
  updatesFlow,
];
