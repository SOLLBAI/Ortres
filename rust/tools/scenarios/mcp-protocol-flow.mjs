import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, launchThread, makeIds, waitForRun } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep } from "./harness.mjs";
import { AGENT, call, door, holderProvider, mintClient, request } from "./mcp-endpoint-flow.mjs";

const VERSION = "mcp-protocol-version";
const NEWEST = "2026-07-28";
const clientInfo = { name: "scenario", version: "1.0.0" };
const initialize = (params) =>
  request("open", "initialize", {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo,
    ...params,
  });
const notify = (method, params) => ({
  jsonrpc: "2.0",
  method,
  ...(params === undefined ? {} : { params }),
});

/** Whether ortresd words this refusal of a call itself, also for a tool that Node runs. */
export const wordedHere = (body) =>
  /"error":\{"code":-32602,"message":"(?:Tool '.*' not found|Invalid parameters for tool '[^']*': Unknown argument)/u.test(
    body,
  );

/**
 * The protocol of `/mcp` around its tools: how a session opens and ends, what each method, header
 * and kind of message gets, and that one session serves calls of ortresd and of Node alike.
 */
export const mcpProtocolFlow = {
  name: "mcp-protocol",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 900;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let files;
    const server = await startPeer({
      prepare(folder) {
        files = {
          door: NodePath.join(folder, "door.json"),
          release: NodePath.join(folder, "release"),
        };
        return {
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: AGENT,
            // Without Node the instructions never speak of a browser.
            enableAgentBrowserAccess: false,
            providerInstances: { [AGENT.instanceId]: holderProvider(repoRoot, files) },
          },
        };
      },
    });

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-protocol"));
      await createProject(server.client, ids, workspace, "MCP protocol");
      const threadId = nextId();
      await launchThread(server.client, {
        commandId: nextId(),
        threadId,
        projectId: ids.projectId,
        title: "MCP protocol",
        modelSelection: AGENT,
        initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
      });
      const deadline = Date.now() + 60_000;
      while (!NodeFS.existsSync(files.door)) {
        if (Date.now() > deadline) throw new Error("The agent did not start");
        await sleep(50);
      }
      const { url, authorization } = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
      const mask = createPathMask([["TMP", server.tmp]]);
      const agent = door({ url, mask }, authorization);
      const nobody = door({ url, mask }, "Bearer not-a-token");
      const token = await mintClient(repoRoot, server, "read-only");
      const outside = door({ url: new URL("/mcp", server.origin).href, mask }, token);

      // Opening.
      const session = await agent.open();
      const id = session.id;
      record("open", session.opened);
      record("open.outside", (await outside.open()).opened);
      const real = {
        protocolVersion: "2025-11-25",
        capabilities: {
          roots: { listChanged: true },
          sampling: {},
          elicitation: { form: {} },
          experimental: { "a.b": { c: 1 } },
          extensions: { "io.modelcontextprotocol/ui": { mimeTypes: ["text/html"] } },
          tasks: { list: {} },
        },
        clientInfo: { ...clientInfo, title: "Scenario", icons: [], websiteUrl: "https://a.test" },
      };
      record("open.rich", (await agent.open({}, initialize(real))).opened);
      record("open.versionHeader", (await agent.open({ [VERSION]: "2020-01-01" })).opened);
      for (const [name, params] of [
        ["protocolVersion", { protocolVersion: 1 }],
        ["capabilities", { capabilities: [] }],
        ["roots", { capabilities: { roots: { listChanged: "yes" } } }],
        ["experimental", { capabilities: { experimental: { a: 1 } } }],
        ["extensions", { capabilities: { extensions: { plain: {} } } }],
        ["clientInfo", { clientInfo: { name: "scenario" } }],
        ["title", { clientInfo: { ...clientInfo, title: null } }],
      ]) {
        record(`open.odd.${name}`, await agent.send("POST", {}, initialize(params)));
      }
      record("open.notification", await agent.send("POST", {}, notify("initialize", {})));
      record("open.again", await session.post(initialize()));
      record("open.again.version", await session.post(initialize(), { [VERSION]: "2020-01-01" }));

      // Messages without a session.
      const bare = (body, headers = {}) => agent.send("POST", headers, body);
      record("bare.ping", await bare(request(1, "ping")));
      record("bare.initialized", await bare(notify("notifications/initialized")));
      record("bare.response", await bare({ jsonrpc: "2.0", id: 1, result: {} }));
      record("bare.invalid", await bare({ jsonrpc: "2.0", id: 2 }));
      record("bare.scalar", await bare("7"));
      record("bare.null", await bare("null"));
      record("bare.notJson", await bare("{"));
      record("bare.empty", await bare(""));
      record("bare.batch", await bare([request(1, "ping")]));
      record("bare.batch.empty", await bare([]));
      record("bare.version", await bare(request(3, "ping"), { [VERSION]: "2020-01-01" }));

      // Messages in one.
      const { post } = session;
      record("ping", await post(request(1, "ping")));
      record("ping.params", await post(request("two", "ping", { _meta: { progressToken: 1 } })));
      for (const method of [
        "resources/list",
        "resources/templates/list",
        "prompts/list",
        "tools/list",
      ]) {
        if (method !== "tools/list") record(method, await post(request(2, method)));
        record(`${method}.cursor`, await post(request(3, method, { cursor: "x" })));
        record(`${method}.cursor.empty`, await post(request(3, method, { cursor: "" })));
        record(`${method}.cursor.number`, await post(request(3, method, { cursor: 1 })));
      }
      record("resources/read", await post(request(4, "resources/read", { uri: "a://b" })));
      record(
        "resources/subscribe",
        await post(request(5, "resources/subscribe", { uri: "a://b" })),
      );
      record("prompts/get", await post(request(6, "prompts/get", { name: "none" })));
      record("logging/setLevel", await post(request(7, "logging/setLevel", { level: "error" })));
      record(
        "logging/setLevel.unknown",
        await post(request(8, "logging/setLevel", { level: "x" })),
      );
      record("skills/list", await post(request(9, "skills/list")));
      record("server/discover", await post(request(10, "server/discover")));
      record("unknown", await post(request(11, "no/such", { a: 1 })));
      record("unknown.quoted", await post(request(12, 'no "such"\n')));
      record("unknown.empty", await post(request(13, "")));
      record("notification.asRequest", await post(request(14, "notifications/initialized")));
      for (const [name, message] of [
        ["initialized", notify("notifications/initialized", {})],
        ["roots", notify("notifications/roots/list_changed")],
        ["progress", notify("notifications/progress", { progressToken: 1, progress: 1 })],
        ["progress.invalid", notify("notifications/progress", {})],
        ["cancelled.unknown", notify("notifications/cancelled", { requestId: 99 })],
        ["cancelled.invalid", notify("notifications/cancelled")],
        ["unknown", notify("notifications/no/such")],
        ["ping", notify("ping")],
        ["result", { jsonrpc: "2.0", id: 1, result: {} }],
        ["error", { jsonrpc: "2.0", id: null, error: { code: 1, message: "x" } }],
        ["both", { jsonrpc: "2.0", id: 1, result: {}, error: {} }],
        ["version", { ...request(1, "ping"), jsonrpc: "1.0" }],
        ["idObject", request({}, "ping")],
        ["methodNumber", request("text", 7)],
        ["scalar", "7"],
        ["batch.empty", []],
        ["batch.notifications", [notify("notifications/initialized")]],
      ]) {
        record(`message.${name}`, await post(message));
      }

      // Headers.
      const ping = request("text", "ping");
      record("version.none", await agent.send("POST", { "mcp-session-id": id }, ping));
      for (const version of ["2020-01-01", "2025-03-26", NEWEST]) {
        record(`version.${version}`, await post(ping, { [VERSION]: version }));
        record(
          `version.${version}.notification`,
          await post(notify("notifications/initialized"), { [VERSION]: version }),
        );
        record(`version.${version}.batch`, await post([ping], { [VERSION]: version }));
        record(`version.${version}.notJson`, await post("{", { [VERSION]: version }));
      }
      for (const [name, type] of [
        ["charset", "application/json; charset=utf-8"],
        ["upper", "Application/JSON"],
        ["jsonRpc", "application/json-rpc"],
        ["form", "application/x-www-form-urlencoded"],
      ]) {
        record(`contentType.${name}`, await post(ping, { "content-type": type }));
      }
      for (const [name, accept] of [
        ["any", "*/*"],
        ["json", "application/json"],
        ["events", "text/event-stream"],
        ["upper", "Text/Event-Stream , APPLICATION/JSON"],
        ["quality", "application/json;q=0.5, text/event-stream;q=0"],
        ["parameters", "application/json; a=b, text/event-stream; charset=utf-8"],
      ]) {
        record(`accept.${name}`, await post(ping, { accept }));
      }
      record("query", (await door({ url: `${url}?a=1`, mask }, authorization).open()).opened);

      // Other methods.
      const inside = { "mcp-session-id": id };
      record("get", await agent.send("GET", { accept: "text/event-stream", ...inside }));
      record("get.resume", await agent.send("GET", { "last-event-id": "1", ...inside }));
      record("get.nobody", await nobody.send("GET", inside));
      record("get.origin", await agent.send("GET", { origin: "https://example.com" }));
      record("put", await agent.send("PUT", inside, ""));
      record("options", await agent.send("OPTIONS", inside));
      record(
        "options.origin",
        await agent.send("OPTIONS", { origin: "https://example.com", ...inside }),
      );

      // Calls that Node answers for ortresd, some of them, and calls that ortresd answers.
      const both = await agent.open();
      const wrong = { html: 7 };
      record("call.schema", await both.post(call(1, "html_preview", wrong)));
      record("call.extra", await both.post(call(2, "html_preview", { extra: 1 })));
      record("call.unknownArgument", await both.post(call(3, "send_to_user", { extra: 1 })));
      const many = Object.fromEntries(
        ["b", "a", 'quo"te', "ý", "e", "f", "g"].map((name) => [name, 1]),
      );
      record("call.unknownArguments", await both.post(call(4, "t3_theme_read", many)));
      record(
        "call.unknownArguments.numbers",
        await both.post(call(5, "t3_theme_read", { b: 1, 2: 1, 1: 1 })),
      );
      record(
        "call.unknownArgument.long",
        await both.post(call(6, "t3_theme_read", { ["x".repeat(65)]: 1 })),
      );
      record("call.message", await both.post(call(7, "send_to_user", { message: "Hi" })));
      record("call.missing", await both.post(call(8, "send_to_user", {})));
      record("call.unknownTool", await both.post(call(9, 'no "tool"', { a: 1 })));
      record("call.hiddenTool", await both.post(call(10, "team_read", { a: 1 })));
      record("call.badMode", await both.post(call(17, "team_read", {}), { "t3-mode-limit": "x" }));
      record("level", await both.post(request(18, "logging/setLevel", { level: "debug" })));
      const together = await Promise.all(
        [11, 12, 13, 14].map((each) => both.post(call(each, "html_preview", wrong))),
      );
      record("call.together", together);
      record("call.nobody", await nobody.send("POST", { "mcp-session-id": both.id }, ping));

      // Another caller of the same machine may use a session it knows.
      const other = { "mcp-session-id": both.id };
      record("shared.ping", await outside.send("POST", other, ping));
      record("shared.call", await outside.send("POST", other, call(15, "no_such_tool", {})));

      // Ending.
      const end = (headers) => agent.send("DELETE", headers);
      record("end.none", await end({}));
      record("end.unknown", await end({ "mcp-session-id": "nobody" }));
      record("end.version", await end({ ...other, [VERSION]: "2020-01-01" }));
      record("end.newest", await end({ ...other, [VERSION]: NEWEST }));
      record("end.nobody", await nobody.send("DELETE", other));
      record("end.kept", await both.post(ping));
      record("end", await both.end());
      record("end.ping", await both.post(ping));
      record("end.batch", await both.post([ping]));
      record("end.notJson", await both.post("{"));
      record("end.initialize", await both.post(initialize()));
      record("end.version.unsupported", await both.post(ping, { [VERSION]: "2020-01-01" }));
      record("end.call", await both.post(call(16, "html_preview", wrong)));
      record("end.other", await post(ping));

      NodeFS.writeFileSync(files.release, "");
      record("turn", (await waitForRun(server.client, threadId, 1)).status);
    } finally {
      await server.stop();
    }
  },
};
