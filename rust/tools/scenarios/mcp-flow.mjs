import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { isolate } from "./codex-flow.mjs";
import { createProject, getProjection, launchThread, makeIds, waitForRun } from "./flows.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";

const AGENT = { instanceId: "scenarioAgent", model: "default" };
const CODEX = { instanceId: "scenarioCodex", model: "scenario-codex" };

const toolItems = ({ turnItems }) =>
  turnItems
    .filter(({ type }) => type === "dynamic_tool")
    .map(({ toolName, status, output }) => ({ toolName, status, output }));

/** Attachment ids hold the thread's id and a new one; the record needs only that there is one. */
const withoutIds = (value) =>
  JSON.parse(
    JSON.stringify(value, (key, item) =>
      key === "attachmentId" && typeof item === "string" ? "<ATTACHMENT>" : item,
    ),
  );

/** What an agent did through the MCP servers of its thread, as the user sees it in the chat. */
export const mcpFlow = {
  name: "mcp-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 100;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let codex;
    let agentLog;
    const start = (tmp) =>
      startPeer({
        tmp,
        prepare(folder) {
          codex ??= isolate(folder, repoRoot);
          agentLog = NodePath.join(folder, "agent.ndjson");
          return {
            env: codex.env,
            settings: {
              projectSettingsFolded: true,
              defaultModelSelection: AGENT,
              providerInstances: {
                [AGENT.instanceId]: {
                  driver: "acpRegistry",
                  displayName: "Scenario agent",
                  enabled: true,
                  config: {
                    source: "local",
                    commandPath: process.execPath,
                    commandArgs: [
                      NodePath.join(repoRoot, "rust/tools/scenarios/fake-acp.mjs"),
                      agentLog,
                    ],
                  },
                },
                [CODEX.instanceId]: {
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

    let server = await start();
    const launch = async (modelSelection, text) => {
      const threadId = nextId();
      await launchThread(server.client, {
        commandId: nextId(),
        threadId,
        projectId: ids.projectId,
        title: "MCP thread",
        modelSelection,
        initialMessage: { messageId: nextId(), text, attachments: [] },
      });
      return threadId;
    };
    const send = async (threadId, modelSelection, text) => {
      const command = {
        type: "message.dispatch",
        createdBy: "user",
        creationSource: "web",
        commandId: nextId(),
        threadId,
        messageId: nextId(),
        text,
        attachments: [],
        modelSelection,
        dispatchMode: { type: "start_immediately" },
      };
      const exit = await server.client.request("orchestration.dispatchCommand", command);
      unwrapExit(exit, "message.dispatch");
    };
    const completed = async (threadId, ordinal) => {
      const run = await waitForRun(server.client, threadId, ordinal);
      if (run.status !== "completed") throw new Error(`Run ${ordinal} is ${run.status}`);
      return getProjection(server.client, threadId);
    };
    const until = async (what, holds) => {
      const deadline = Date.now() + 60_000;
      for (;;) {
        const held = await holds();
        if (held) return held;
        if (Date.now() > deadline) throw new Error(`Waited too long for ${what}`);
        await sleep(50);
      }
    };
    /** The page and the message that the agent's last turn showed. */
    const shownBy = (projection, turn) => {
      const items = toolItems(projection).slice(-2);
      const [page, message] = items;
      const missing = [
        ...(page?.output?.htmlRender?.attachmentId ? [] : ["the page"]),
        ...(message?.output?.sentMessage === `Message of turn ${turn}` ? [] : ["the message"]),
      ];
      if (missing.length > 0) {
        throw new Error(
          `The chat lacks ${missing.join(" and ")} of turn ${turn}: ${JSON.stringify(items)}`,
        );
      }
      return withoutIds(items);
    };

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-mcp"));
      await createProject(server.client, ids, workspace, "MCP Project");

      const agentThread = await launch(AGENT, "Show turn 1");
      record("mcp.results", shownBy(await completed(agentThread, 1), 1));
      await send(agentThread, AGENT, "Show turn 2");
      record("mcp.results.nextTurn", shownBy(await completed(agentThread, 2), 2));

      const appThread = await launch(CODEX, "Show the app");
      const withApp = await until("the app and the sign-in it asks for", async () => {
        const projection = await getProjection(server.client, appThread);
        const app = projection.turnItems.find(({ output }) => output?.t3McpApp !== undefined);
        const notice = projection.turnItems.find(({ mcpSignIn }) => mcpSignIn !== undefined);
        return app && notice && { app, notice };
      });
      record("mcp.app", withoutIds(toolItems({ turnItems: [withApp.app] })));
      record("mcp.signIn.notice", {
        title: withApp.notice.title,
        server: withApp.notice.mcpSignIn.server,
      });
      const app = { threadId: appThread, itemId: withApp.app.id };
      const signIn = {
        threadId: appThread,
        providerThreadId: withApp.notice.providerThreadId,
        server: withApp.notice.mcpSignIn.server,
      };
      const ask = (tag, payload) => server.client.request(tag, payload);
      const succeed = async (tag, payload) => unwrapExit(await ask(tag, payload), tag);
      const call = { ...app, name: "get_weather", arguments: { city: "Bergen" } };

      record(
        "mcpApps.toolInfo",
        await succeed("mcpApps.toolInfo", { ...app, name: "get_weather" }),
      );
      record("mcpApps.callTool", await succeed("mcpApps.callTool", call));
      record(
        "mcpApps.callTool.modelOnly",
        await ask("mcpApps.callTool", { ...call, name: "model_only" }),
      );
      record(
        "mcpApps.readResource",
        await succeed("mcpApps.readResource", { ...app, uri: "ui://weather/dashboard" }),
      );
      record(
        "mcpApps.updateModelContext",
        await succeed("mcpApps.updateModelContext", {
          ...app,
          conversationThreadId: appThread,
          structuredContent: { city: "Bergen" },
        }),
      );

      const { authorizationUrl, signedInAt } = await succeed("provider.mcpSignIn.start", signIn);
      const page = new URL(authorizationUrl);
      record("provider.mcpSignIn.start", { page: page.origin + page.pathname, signedInAt });
      const callback = new URL(page.searchParams.get("redirect_uri"));
      callback.searchParams.set("code", "scenario-code");
      callback.searchParams.set("state", page.searchParams.get("state"));
      record(
        "provider.mcpSignIn.complete.foreign",
        await ask("provider.mcpSignIn.complete", {
          ...signIn,
          callbackUrl: "https://elsewhere.example/?code=1&state=2",
        }),
      );
      record(
        "provider.mcpSignIn.complete",
        await succeed("provider.mcpSignIn.complete", { ...signIn, callbackUrl: callback.href }),
      );
      // The sign-in was what the turn waited for.
      const signedIn = await completed(appThread, 1);
      const last = signedIn.messages.findLast(({ role }) => role === "assistant")?.text;
      record("mcp.signIn.turn", last);
      record("provider.mcpSignIn.start.again", await succeed("provider.mcpSignIn.start", signIn));

      await server.stop({ keep: true });
      server = await start(server.tmp);
      // No session of either thread runs yet, and asking starts none.
      record("mcpApps.callTool.stopped", await ask("mcpApps.callTool", call));
      record("provider.mcpSignIn.start.stopped", await ask("provider.mcpSignIn.start", signIn));
      await send(agentThread, AGENT, "Show turn 3");
      record("mcp.results.afterRestart", shownBy(await completed(agentThread, 3), 3));

      const calls = NodeFS.readFileSync(agentLog, "utf8").trim().split("\n");
      record(
        "mcp.calls",
        calls.map((line) => JSON.parse(line)),
      );
      codex.check();
    } finally {
      await server.stop();
    }
  },
};
