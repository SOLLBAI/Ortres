import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, launchThread, makeIds } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep } from "./harness.mjs";
import { AGENT, call, door, holderProvider, noteNodeCalls } from "./mcp-endpoint-flow.mjs";
import { wordedHere } from "./mcp-protocol-flow.mjs";

const WAIT_MS = 60_000;
const NEEDS_NODE = "Browser tabs on the server need Node";
const NO_TAB = { tabId: "tab_missing" };

/** What fails or answers without a page, so that no Chromium is needed. */
const CALLS = [
  ["preview_navigate", { ...NO_TAB, url: "http://127.0.0.1:1" }],
  ["preview_snapshot", NO_TAB],
  ["preview_act", { ...NO_TAB, action: "click", locator: "role=button" }],
  ["preview_evaluate", { ...NO_TAB, expression: "1" }],
  ["preview_wait_for", { ...NO_TAB, text: "Ready", timeoutMs: 500 }],
  ["preview_resize", { ...NO_TAB, mode: "fill" }],
  ["preview_set_appearance", { ...NO_TAB, colorScheme: "dark" }],
  ["preview_dialog", { ...NO_TAB, accept: true }],
  ["preview_recording_start", NO_TAB],
  ["preview_recording_stop", NO_TAB],
  ["t3_preview_close", NO_TAB],
];

/** What Node's schemas refuse, in Node's words. */
const REFUSED = [
  ["preview_open", { ...NO_TAB, reuseExistingTab: false }],
  ["preview_navigate", {}],
  ["preview_act", { action: "click" }],
  ["preview_act", { action: "scroll", locator: "role=list" }],
  ["preview_resize", { mode: "freeform", width: 300 }],
  ["preview_wait_for", {}],
  ["preview_snapshot", { size: "large" }],
  ["t3_preview_list", { cursor: -1 }],
];

/**
 * The preview tools as a running agent whose thread has no tab. ortresd answers them itself and
 * asks the browser in Node; a witness in Node says which calls reached Node's `/mcp`.
 */
export const mcpPreviewToolsFlow = {
  name: "mcp-preview-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 700;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let files;
    const server = await startPeer({
      prepare(folder) {
        files = {
          door: NodePath.join(folder, "door.json"),
          release: NodePath.join(folder, "release"),
          inNode: NodePath.join(folder, "node-calls.txt"),
        };
        return {
          env: noteNodeCalls(files.inNode),
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: AGENT,
            enableAgentBrowserAccess: true,
            providerInstances: { [AGENT.instanceId]: holderProvider(repoRoot, files) },
          },
        };
      },
    });
    const hasNode = server.backend !== "without-node";
    const takenOver =
      hasNode &&
      server.backend !== "node" &&
      NodeFS.existsSync(
        NodePath.join(server.home, "userdata", "orchestration-backups", "current.json"),
      );
    const mask = createPathMask([["TMP", server.tmp]]);
    const misplaced = [];

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-preview"));
      await createProject(server.client, ids, workspace, "MCP previews");
      await launchThread(server.client, {
        commandId: nextId(),
        threadId: nextId(),
        projectId: ids.projectId,
        title: "Caller",
        modelSelection: AGENT,
        initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
      });
      const deadline = Date.now() + WAIT_MS;
      while (!NodeFS.existsSync(files.door)) {
        if (Date.now() > deadline) throw new Error("Timed out waiting for the agent");
        await sleep(50);
      }
      const inside = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
      const session = await door({ url: inside.url, mask }, inside.authorization).open();

      let requests = 0;
      const ask = async (name, args, node = false) => {
        const id = ++requests;
        const answer = await session.post(call(id, name, args));
        const reached =
          NodeFS.existsSync(files.inNode) &&
          NodeFS.readFileSync(files.inNode, "utf8").includes(`${session.id} ${id} `);
        const goesToNode = takenOver ? node && !wordedHere(answer.body) : hasNode;
        if (reached !== goesToNode) {
          misplaced.push(`${name}: answered by ${reached ? "Node" : "ortresd"}`);
        }
        const body = answer.body.startsWith("{") ? JSON.parse(answer.body) : undefined;
        return { status: answer.status, result: body?.result ?? body?.error ?? answer.body };
      };

      if (!hasNode) {
        // Node words the refusal of wrong arguments of the `t3_` tools.
        const rest = REFUSED.filter(([name]) => !name.startsWith("t3_"));
        const calls = [["preview_status", {}], ["t3_preview_list", {}], ...CALLS, ...rest];
        for (const [name, args] of calls) {
          const { result } = await ask(name, args);
          const said = JSON.stringify(result);
          if (!result.isError || !said.includes(NEEDS_NODE)) {
            throw new Error(`${name} does not say what is missing: ${said}`);
          }
        }
        throw new Error(`Every preview tool says: ${NEEDS_NODE}`);
      }

      // The browser may still be connecting to the broker.
      let status = await ask("preview_status", {});
      while (status.result.isError && Date.now() < deadline) {
        await sleep(50);
        status = await ask("preview_status", {});
      }
      record("preview_status", status);
      for (const [name, args] of CALLS) record(name, await ask(name, args));
      for (const [name, args] of REFUSED) {
        record(`${name} ${JSON.stringify(args)}`, await ask(name, args, true));
      }
      const { sessions, nextCursor } = (await ask("t3_preview_list", { limit: 5 })).result
        .structuredContent;
      record("t3_preview_list", { sessions, nextCursor });
    } finally {
      NodeFS.writeFileSync(files.release, "");
      await server.stop();
    }
    // Were the witness to see nothing, ortresd would seem to have answered everything.
    if (server.backend === "node" && misplaced.length > 0) {
      throw new Error(`The witness missed calls: ${misplaced.join("; ")}`);
    }
    record("calls that ran in the wrong server", misplaced);
  },
};
