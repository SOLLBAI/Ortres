import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { authClient, signInMcpApp } from "./auth-requests.mjs";
import { createProject, launchThread, makeIds, waitForRun } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep, unwrapExit } from "./harness.mjs";

export const AGENT = { instanceId: "scenarioHolder", model: "default" };
const VERSION = "2025-06-18";
const THEME = {
  version: 1,
  name: "Scenario Look",
  appearance: "dark",
  canvas: "#101010",
  accent: "#7aa2f7",
  css: "[data-chat-header] { border-bottom: 1px solid red; }",
};
/** Of the connection, not of the answer. */
const CONNECTION = new Set([
  "connection",
  "content-length",
  "date",
  "keep-alive",
  "transfer-encoding",
]);

const clientInfo = { name: "scenario", version: "1.0.0" };
const initialize = (protocolVersion = VERSION) => ({
  jsonrpc: "2.0",
  id: "open",
  method: "initialize",
  params: { protocolVersion, capabilities: {}, clientInfo },
});
export const request = (id, method, params) => ({
  jsonrpc: "2.0",
  id,
  method,
  ...(params === undefined ? {} : { params }),
});
export const call = (id, name, args) =>
  request(id, "tools/call", { name, ...(args === undefined ? {} : { arguments: args }) });

export function door({ url, mask }, authorization) {
  const masked = (text) =>
    mask(text)
      .replaceAll(new URL(url).host, "<HOST>")
      // The name of this machine.
      .replaceAll(/(\\?"label\\?":\\?")[^"\\]*/gu, "$1<LABEL>");
  const send = async (method, headers, body) => {
    const response = await fetch(url, {
      method,
      headers: {
        ...(method === "POST"
          ? { "content-type": "application/json", accept: "application/json, text/event-stream" }
          : {}),
        ...(authorization === undefined ? {} : { authorization }),
        ...headers,
      },
      ...(body === undefined
        ? {}
        : { body: typeof body === "string" ? body : JSON.stringify(body) }),
    });
    return {
      status: response.status,
      headers: Object.fromEntries(
        [...response.headers]
          .filter(([name]) => !CONNECTION.has(name))
          .map(([name, value]) => [name, masked(value)]),
      ),
      body: masked(await response.text()),
    };
  };
  return {
    send,
    /** Opens a session and returns what sends in it, with `opened`, the answer to `initialize`. */
    async open(headers = {}, message = initialize()) {
      const opened = await send("POST", headers, message);
      const own = {
        ...headers,
        "mcp-session-id": opened.headers["mcp-session-id"],
        "mcp-protocol-version": VERSION,
      };
      return {
        opened,
        id: own["mcp-session-id"],
        post: (body, more) => send("POST", { ...own, ...more }, body),
        end: () => send("DELETE", own),
      };
    },
  };
}

/** The agent of `AGENT`, which writes to `files.door` how it reaches `/mcp`. */
export const holderProvider = (repoRoot, files) => ({
  driver: "acpRegistry",
  displayName: "Scenario holder",
  enabled: true,
  config: {
    source: "local",
    commandPath: process.execPath,
    commandArgs: [
      NodePath.join(repoRoot, "rust/tools/scenarios/fake-mcp-holder.mjs"),
      files.door,
      files.release,
    ],
  },
});

/** What makes the server's Node process note in `file` each tool call that reaches it, one line `<session> <id> <tool>`. */
export const noteNodeCalls = (file) => ({
  NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ""} --import=${new URL("./note-mcp-calls.mjs", import.meta.url).href}`,
  SCENARIO_MCP_CALLS: file,
});

export const namesIn = ({ body }) => JSON.parse(body).result.tools.map(({ name }) => name);

/** The `authorization` header of a new outside client: its access, and `link` for a peer. */
export async function mintClient(repoRoot, server, access, kind) {
  const link = kind === "link";
  // Only the server may write who is signed in, so the client signs in as a real one does.
  const auth = authClient(server, repoRoot, () => {});
  const allowLinks = async (linkedEnvironmentsEnabled) =>
    unwrapExit(
      await server.client.request("server.updateSettings", {
        patch: { linkedEnvironmentsEnabled },
      }),
      "server.updateSettings",
    );
  if (link) await allowLinks(true);
  try {
    return `Bearer ${await signInMcpApp(auth, access, { link })}`;
  } finally {
    if (link) await allowLinks(false);
  }
}

/** The server's `/mcp` itself, spoken to as a running agent and as outside clients. */
export const mcpEndpointFlow = {
  name: "mcp-endpoint",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 200;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let files;
    const server = await startPeer({
      prepare(folder) {
        files = {
          door: NodePath.join(folder, "door.json"),
          release: NodePath.join(folder, "release"),
        };
        const themes = NodePath.join(folder, "home", "userdata", "themes");
        NodeFS.mkdirSync(themes, { recursive: true });
        NodeFS.writeFileSync(NodePath.join(themes, "scenario-look.json"), JSON.stringify(THEME));
        return {
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: AGENT,
            defaultTheme: "scenario-look",
            providerInstances: {
              [AGENT.instanceId]: holderProvider(repoRoot, files),
            },
          },
        };
      },
    });
    const mint = (...args) => mintClient(repoRoot, server, ...args);

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-endpoint"));
      await createProject(server.client, ids, workspace, "MCP endpoint");
      const threadId = nextId();
      await launchThread(server.client, {
        commandId: nextId(),
        threadId,
        projectId: ids.projectId,
        title: "MCP endpoint",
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
      const inside = { url, mask };
      const outside = { url: new URL("/mcp", server.origin).href, mask };

      const agent = door(inside, authorization);
      const session = await agent.open();
      record("initialize", session.opened);
      record("initialize.newer", (await agent.open({}, initialize("2025-11-25"))).opened);
      record("initialize.unknown", (await agent.open({}, initialize("1999-01-01"))).opened);
      record("initialize.invalid", await agent.send("POST", {}, request("open", "initialize", {})));
      record("initialize.inSession", await session.post(initialize()));
      record(
        "initialized",
        await session.post({ jsonrpc: "2.0", method: "notifications/initialized" }),
      );
      record("ping", await session.post(request(1, "ping")));
      const listed = await session.post(request("list", "tools/list"));
      record("tools.list.agent", listed);
      record("tools.list.agent.names", namesIn(listed));
      record(
        "tools.list.emptyParams",
        (await session.post(request(2, "tools/list", {}))).body.length,
      );
      record("tools.list.cursor", await session.post(request(3, "tools/list", { cursor: "x" })));

      const deferring = await agent.open({ "t3-tool-exposure": "deferred" });
      record("deferred.list", namesIn(await deferring.post(request(1, "tools/list"))));
      const search = (id, query) => call(id, "tool_search", { query });
      record("deferred.search", await deferring.post(search(2, "restyle theme")));
      record("deferred.search.none", await deferring.post(search(3, "zzzz")));
      record("deferred.search.many", await deferring.post(search("many", "thread")));
      record("deferred.search.tooLong", await deferring.post(search(4, "x".repeat(501))));
      record("deferred.list.loaded", namesIn(await deferring.post(request(5, "tools/list"))));
      record("search.eager", await session.post(search(6, "environment")));

      record("theme.read", await session.post(call("theme", "t3_theme_read", {})));
      record("theme.read.noArguments", await session.post(call(7, "t3_theme_read")));
      record(
        "theme.read.one",
        await session.post(call(8, "t3_theme_read", { themeId: "scenario-look" })),
      );
      record(
        "theme.read.missing",
        await session.post(call(9, "t3_theme_read", { themeId: "not-there" })),
      );
      record("theme.read.badId", await session.post(call(10, "t3_theme_read", { themeId: "No!" })));
      record("theme.read.badType", await session.post(call(11, "t3_theme_read", { themeId: 7 })));
      record(
        "theme.read.unknownArgument",
        await session.post(call(12, "t3_theme_read", { theme: "x", themeId: "scenario-look" })),
      );
      record("theme.read.arrayArguments", await session.post(call(13, "t3_theme_read", [])));
      record("environment.read", await session.post(call(14, "t3_environment_read", {})));
      record("forwarded.badArguments", await session.post(call(15, "send_to_user", {})));
      record("forwarded.message", await session.post(call(16, "send_to_user", { message: "Hi" })));
      record("tool.unknown", await session.post(call(17, "no_such_tool", {})));
      record("tool.hidden", await session.post(call(18, "team_read", {})));
      record("tool.noName", await session.post(request(19, "tools/call", {})));
      record("method.unknown", await session.post(request(20, "no/such")));

      record("body.notJson", await session.post("{"));
      record("body.batch", await session.post([request(21, "ping")]));
      record("body.notRequest", await session.post({ jsonrpc: "2.0", id: 22 }));
      record("body.nullId", await session.post({ ...request(null, "tools/list") }));
      record("body.floatId", await session.post('{"jsonrpc":"2.0","id":1.50,"method":"ping"}'));
      record("header.contentType", await session.post("{}", { "content-type": "text/plain" }));
      record(
        "header.accept",
        await session.post(request(23, "tools/list"), { accept: "application/json" }),
      );
      record(
        "header.version",
        await session.post(request(24, "tools/list"), { "mcp-protocol-version": "2020-01-01" }),
      );
      record(
        "header.otherVersion",
        await session.post(request(25, "tools/list"), { "mcp-protocol-version": "2026-07-28" }),
      );
      record("header.noSession", await agent.send("POST", {}, request(26, "tools/list")));
      record(
        "header.unknownSession",
        await agent.send("POST", { "mcp-session-id": "nobody" }, request(27, "tools/list")),
      );
      record(
        "header.origin",
        await session.post(request(28, "tools/list"), { origin: "https://example.com" }),
      );
      record("method.get", await agent.send("GET", { accept: "text/event-stream" }));

      record("credential.none", await door(inside).send("POST", {}, initialize()));
      const wrong = door(inside, "Bearer not-a-token");
      record("credential.wrong", await wrong.send("POST", {}, initialize()));
      record(
        "credential.wrong.inSession",
        await wrong.send("POST", { "mcp-session-id": session.id }, request(29, "tools/list")),
      );
      record(
        "credential.wrong.call",
        await wrong.send("POST", { "mcp-session-id": session.id }, call(30, "t3_theme_read", {})),
      );
      record("credential.scheme", await door(inside, "Basic eDp5").send("POST", {}, initialize()));

      for (const access of ["full-access", "read-only"]) {
        const client = door(outside, await mint(access));
        const own = await client.open();
        record(`outside.${access}.initialize`, own.opened);
        const asked = Date.now();
        record(
          `outside.${access}.list`,
          namesIn(await own.post(request(1, "tools/list"), { "t3-tool-exposure": "deferred" })),
        );
        // ortresd hands a request over after 10 s without word of its caller: right, but useless.
        if (Date.now() - asked > 8_000) throw new Error("ortresd was not told who the caller is");
        record(
          `outside.${access}.theme`,
          await own.post(call(2, "t3_theme_read", { themeId: "not-there" })),
        );
        record(
          `outside.${access}.themeSet`,
          await own.post(call(3, "t3_theme_set", { themeId: "not-there" })),
        );
        record(`outside.${access}.search`, await own.post(call(4, "tool_search", { query: "x" })));
        record(
          `outside.${access}.badMode`,
          await own.post(call(5, "t3_theme_read", {}), { "t3-mode-limit": "wide" }),
        );
        record(`outside.${access}.end`, await own.end());
        record(`outside.${access}.ended`, await own.post(call(6, "t3_theme_read", {})));
      }
      record(
        "outside.link",
        (await door(outside, await mint("full-access", "link")).open()).opened,
      );

      // A tool that waits, cut short by its caller and by the end of its session.
      const wait = (id, timeoutMs) => call(id, "t3_thread_wait", { threadId, timeoutMs });
      const waiting = session.post(wait("wait", 60_000));
      await sleep(500);
      record(
        "cancel",
        await session.post({
          jsonrpc: "2.0",
          method: "notifications/cancelled",
          params: { requestId: "wait" },
        }),
      );
      record("cancelled", await waiting);
      const brief = await agent.open();
      const ending = brief.post(wait(1, 60_000));
      await sleep(500);
      record("end.running", await brief.end());
      record("ended.running", await ending);

      record("end", await deferring.end());
      record("end.again", await deferring.end());
      record("end.list", await deferring.post(request(40, "tools/list")));
      record("end.call", await deferring.post(call(41, "t3_theme_read", {})));
      record("end.forwarded", await deferring.post(call(42, "send_to_user", { message: "Hi" })));
      record("end.none", await agent.send("DELETE", {}));

      NodeFS.writeFileSync(files.release, "");
      const run = await waitForRun(server.client, threadId, 1);
      record("turn", run.status);
    } finally {
      await server.stop();
    }
  },
};
