/** A linked environment reads a thread here, as the owner's apps do through their own server. */
import * as NodePath from "node:path";

import { authClient, bearer, signInMcpApp } from "./auth-requests.mjs";
import { createProject, launchThread, makeIds, summarizeProjection, waitForRun } from "./flows.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";

const PATH = "/api/links/thread";
const HEADERS = ["content-type", "cache-control", "x-accel-buffering", "vary"];

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

/** An open stream: its items as they come, and how it ends. */
async function openStream(origin, threadId, token) {
  const stop = new AbortController();
  const url = `${origin}${PATH}/stream?thread=${encodeURIComponent(threadId)}`;
  const response = await fetch(url, { headers: bearer(token), signal: stop.signal });
  check(response.status === 200, `The stream answered HTTP ${response.status}`);
  const items = [];
  const reading = async () => {
    let text = "";
    const decoder = new TextDecoder();
    for await (const bytes of response.body) {
      const frames = (text + decoder.decode(bytes, { stream: true })).split("\n\n");
      text = frames.pop();
      for (const frame of frames) {
        if (frame.startsWith("data: ")) items.push(JSON.parse(frame.slice("data: ".length)));
      }
    }
    return "ended";
  };
  let state = "open";
  const ended = reading().then(
    (how) => (state = how),
    () => (state = "cut off"),
  );
  return {
    headers: {
      ...Object.fromEntries(HEADERS.map((name) => [name, response.headers.get(name)])),
      expires: !Number.isNaN(Date.parse(response.headers.get("t3-link-expires-at"))),
    },
    state: () => state,
    close: () => stop.abort(),
    async item(wanted) {
      for (const deadline = Date.now() + 15_000; Date.now() < deadline; await sleep(50)) {
        const found = items.find(wanted);
        if (found !== undefined) return found;
      }
      throw new Error("The stream did not bring what it should");
    },
    end: (limit) => Promise.race([ended, sleep(limit).then(() => "still open")]),
  };
}

export const linkThreadsFlow = {
  name: "link-threads",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const server = await startPeer();
    const streams = [];
    try {
      const { client, origin } = server;
      const ids = makeIds();
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-link"));
      await createProject(client, ids, workspace, "Linked");
      const { threadId } = ids;
      await launchThread(client, {
        commandId: ids.launchCommandId,
        threadId,
        projectId: ids.projectId,
        title: "Read from away",
        modelSelection: { instanceId: "devReplay", model: "multi-turn" },
        initialMessage: { messageId: ids.firstMessageId, text: "Hello", attachments: [] },
      });
      await waitForRun(client, threadId, 1);

      const allowLinks = async (linkedEnvironmentsEnabled) => {
        const patch = { linkedEnvironmentsEnabled };
        unwrapExit(await client.request("server.updateSettings", { patch }), "updateSettings");
      };
      await allowLinks(true);
      const auth = authClient(server, repoRoot, record);
      const revoked = await signInMcpApp(auth, "read-only", { link: true });
      const link = await signInMcpApp(auth, "full-access", { link: true });
      const get = (step, status, route, query, token = link) =>
        auth.call(step, status, "GET", `${PATH}/${route}?${new URLSearchParams(query)}`, {
          headers: bearer(token),
        });

      const first = await openStream(origin, threadId, revoked);
      const second = await openStream(origin, threadId, link);
      streams.push(first, second);
      record("stream: headers", first.headers);
      const snapshot = await first.item(({ kind }) => kind === "snapshot");
      record("stream: snapshot", {
        keys: Object.keys(snapshot).sort(),
        projection: summarizeProjection(snapshot.projection),
      });
      unwrapExit(
        await client.request("orchestration.dispatchCommand", {
          type: "thread.metadata.update",
          commandId: ids.secondCommandId,
          threadId,
          title: "Renamed here",
        }),
        "rename",
      );
      const renamed = await first.item(({ event }) => event?.payload?.title === "Renamed here");
      record("stream: event", { keys: Object.keys(renamed).sort(), type: renamed.event.type });

      const turnItem = snapshot.projection.turnItems.at(-1);
      const item = await get(undefined, 200, "item", { thread: threadId, item: turnItem.id });
      record("item", { type: item.body.item?.type, same: item.body.item?.id === turnItem.id });
      const missing = await get(undefined, 200, "item", { thread: threadId, item: "missing" });
      record("item: missing", missing.body);
      await get("history: no cursor", 400, "history", { thread: threadId });
      await get("history: a wrong cursor", 500, "history", { thread: threadId, cursor: "wrong" });
      await get("stream: no thread", 400, "stream", {});
      await get("stream: a missing thread", 404, "stream", { thread: "missing" });

      await auth.call(undefined, 200, "POST", "/oauth/mcp/revoke", { form: { token: revoked } });
      await get("signed out: item", 401, "item", { thread: threadId, item: "x" }, revoked);
      // An open stream looks again every 30 seconds.
      record("signed out: stream", await first.end(35_000));
      record("signed out: the other stream", second.state());
      await allowLinks(false);
      await get("switched off: item", 403, "item", { thread: threadId, item: "x" });
    } finally {
      for (const stream of streams) stream.close();
      await server.stop();
    }
  },
};
