// The `t3` commands that have no flow of their own, each run beside the server of the backend, with
// what the server and the files say afterwards.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { authClient } from "./auth-requests.mjs";
import { commandsOf } from "./commands.mjs";
import { makeGitRepository, sleep, unwrapExit } from "./harness.mjs";
import { expect, expectEqual } from "./thread-flows.mjs";

const REPLAY = ["--provider", "devReplay", "--model"];
const ITEMS_OF_THREE_RUNS = 10;
const NIGHTFALL =
  '{"name":"Nightfall","appearance":"dark","canvas":"#1a1b26","accent":"#7aa2f7"}\n';

const addProject = async (t3, folder, ...options) => {
  const said = await t3.ok(["project", "add", folder, ...options]);
  const id = /^Added project (\S+)/.exec(said)?.[1];
  expect(id !== undefined, "t3 project add names the project", said);
  return { id, said };
};

/** What the running server knows of the project, which the command did not tell it by itself. */
async function projectOf(client, id) {
  let found;
  await new Promise((resolve, reject) => {
    const subscription = client.stream(
      "orchestration.subscribeShell",
      {},
      (item) => {
        // A second one, with these roots, holds only the projects whose repository is known now.
        if (item.kind !== "snapshot" || item.resolvedRepositoryIdentityRoots) return;
        found = item.snapshot.projects.find((project) => project.id === id);
        subscription.interrupt();
        resolve();
      },
      () => reject(new Error("The shell stream ended before its snapshot")),
    );
  });
  return found === undefined
    ? null
    : { title: found.title, workspaceRoot: found.workspaceRoot, tracked: found.trackedFolders };
}

const project = {
  name: "command-project",
  async run({ backend, client }, record) {
    const t3 = commandsOf(backend);
    const folder = makeGitRepository(NodePath.join(backend.tmp, "command-project"));
    const other = NodePath.join(backend.tmp, "command-project-docs");
    NodeFS.mkdirSync(other, { recursive: true });

    record("missing", await t3.refused(["project", "add", NodePath.join(folder, "missing")]));
    record("blankTitle", await t3.refused(["project", "add", folder, "--title", "  "]));
    const { id, said } = await addProject(t3, folder, "--title", "Shop", "--track", other);
    record("add", said);
    record("added", await projectOf(client, id));
    record("again", await t3.refused(["project", "add", folder]));
    record("rename", await t3.ok(["project", "rename", folder, " Store "]));
    record("renamed", await projectOf(client, id));
    record("sameName", await t3.ok(["project", "rename", id, "Store"]));
    record("remove", await t3.ok(["project", "remove", id]));
    record("removed", await projectOf(client, id));
    record("removeAgain", await t3.refused(["project", "remove", id]));
  },
};

/** The thread once each run has its checkpoint, which follows after `--wait` has returned. */
async function shownWithCheckpoints(t3, threadId) {
  const show = () => t3.json(["thread", "show", threadId, "--json"]);
  let shown = await show();
  const deadline = Date.now() + 20_000;
  while (shown.thread.itemCount < ITEMS_OF_THREE_RUNS && Date.now() < deadline) {
    await sleep(100);
    shown = await show();
  }
  return shown;
}

const thread = {
  name: "command-thread",
  async run({ backend }, record) {
    const t3 = commandsOf(backend);
    const folder = makeGitRepository(NodePath.join(backend.tmp, "command-thread"));
    const { id: projectId } = await addProject(t3, folder);
    const inFolder = { cwd: folder };
    try {
      record("listNone", await t3.ok(["thread", "list"], inFolder));
      record("listNoneJson", await t3.json(["thread", "list", "--project", projectId, "--json"]));

      const start = ["thread", "start", projectId];
      const first = await t3.json([
        ...start,
        "Say hello",
        "--title",
        "Greeting",
        ...REPLAY,
        "multi-turn",
        "--wait",
        "--json",
      ]);
      record("start", first);
      record("send", await t3.ok(["thread", "send", first.threadId, "And again", "--wait"]));
      // `-` reads the message.
      record(
        "sendFromInput",
        await t3.ok(["thread", "send", first.threadId, "-", "--wait"], { input: "From a pipe\n" }),
      );
      record("show", await t3.ok(["thread", "show", first.threadId]));
      record("showLast", await t3.ok(["thread", "show", first.threadId, "--messages", "1"]));
      record("showJson", await shownWithCheckpoints(t3, first.threadId));

      const asking = [...start, "Ask me", ...REPLAY, "question", "--wait"];
      const waits = await t3.ended(2, [...asking, "--json"]);
      record("needsInput", { said: JSON.parse(waits.stdout), stderr: waits.stderr });
      const { threadId: waiting } = JSON.parse(waits.stdout);
      record("showWaiting", await t3.ok(["thread", "show", waiting]));

      const listed = await t3.json(["thread", "list", "--json"], inFolder);
      expectEqual(
        listed.map(({ threadId }) => threadId).toSorted(),
        [first.threadId, waiting].toSorted(),
        "The threads that t3 thread list shows",
      );
      record("list", listed);

      record("unknownThread", await t3.refused(["thread", "show", "no-such-thread"]));
      record("unknownProject", await t3.refused(["thread", "start", "no-such-project", "Hello"]));
      record("modelAlone", await t3.refused([...start, "Hello", "--model", "multi-turn"]));
    } finally {
      await t3.ok(["project", "remove", projectId, "--force"]);
    }
    record("removedProject", await t3.refused(["thread", "list", "--project", projectId]));
  },
};

const theme = {
  name: "command-theme",
  async run({ backend, client }, record) {
    const t3 = commandsOf(backend);
    const userdata = NodePath.join(backend.home, "userdata");
    const file = NodePath.join(t3.user, "nightfall.json");
    const published = NodePath.join(userdata, "themes", "nightfall.json");
    NodeFS.writeFileSync(file, NIGHTFALL);
    const stored = () => {
      const settings = JSON.parse(NodeFS.readFileSync(NodePath.join(userdata, "settings.json")));
      return { theme: settings.defaultTheme ?? null, setAt: typeof settings.defaultThemeSetAt };
    };
    try {
      record("none", await t3.ok(["theme", "show"]));
      record("set", await t3.ok(["theme", "set", "ocean"]));
      record("stored", stored());
      record("unknown", await t3.refused(["theme", "set", "nope"]));
      record("publish", await t3.ok(["theme", "set", file]));
      record("published", {
        ...stored(),
        isSame: NodeFS.readFileSync(published, "utf8") === NIGHTFALL,
      });
      record("show", await t3.ok(["theme", "show"]));
      record("clear", await t3.ok(["theme", "clear"]));
      record("cleared", stored());
      unwrapExit(await client.request("server.getSettings", {}), "server.getSettings");
    } finally {
      NodeFS.rmSync(published, { force: true });
    }
  },
};

const status = {
  name: "command-status",
  async run({ backend }, record) {
    const t3 = commandsOf(backend);
    const json = ["status", "--json"];
    record("text", await t3.ok(["status"]));
    record("json", await t3.json(json));
    record("host", await t3.json(json, { extra: { ORTRES_HOST: "0.0.0.0" } }));
    const empty = { named: NodePath.join(backend.tmp, "no-home-yet") };
    record("noHomeYet", await t3.json(json, empty));
    record("refused", await t3.refused(["status", "--nope"]));
  },
};

const pair = {
  name: "command-pair",
  async run({ backend, repoRoot }, record) {
    const t3 = commandsOf(backend);
    const { exchange } = authClient(backend, repoRoot, record);
    const label = "Scenario phone";
    const printed = await t3.ok(["pair", "--label", label, "--scope", "orchestration:read"]);
    const token = /#token=([^\s"]+)/.exec(printed)?.[1];
    expect(token !== undefined, "t3 pair prints a link", printed.length);
    const isDrawn = (line) => /[█▀▄]/u.test(line);
    const lines = printed.split("\n");
    expect(lines.some(isDrawn), "t3 pair draws a code", lines.length);
    record(
      "said",
      lines
        .filter((line) => !isDrawn(line) && line.trim() !== "")
        .map((line) =>
          line
            .replaceAll(token, "<token>")
            .replaceAll(encodeURIComponent(backend.origin), "<ORIGIN>")
            .replaceAll(backend.origin, "<ORIGIN>")
            .replaceAll(`:${backend.port}`, ":<PORT>"),
        ),
    );
    const { body } = await exchange("signsIn", 200, token);
    expectEqual(body.scope, "orchestration:read", "What the paired device may do");
    await exchange("onlyOnce", 401, token);
    record("badScope", await t3.refused(["pair", "--scope", "everything"]));
    const empty = { named: NodePath.join(backend.tmp, "no-server-here") };
    record("noServer", await t3.refused(["pair"], empty));
  },
};

const environment = {
  name: "command-environment",
  async run({ backend, client, startPeer }, record) {
    const t3 = commandsOf(backend);
    const allow = async (server, linkedEnvironmentsEnabled) =>
      unwrapExit(
        await server.request("server.updateSettings", { patch: { linkedEnvironmentsEnabled } }),
        "server.updateSettings",
      );
    record("none", await t3.ok(["environment", "list"]));
    record("noAddress", await t3.refused(["environment", "link"]));
    record("unlinkUnknown", await t3.ok(["environment", "unlink", "no-such-environment"]));

    const peer = await startPeer();
    try {
      await allow(client, true);
      await allow(peer.client, true);
      const there = commandsOf(peer);
      const { credential } = await there.json(["auth", "pairing", "create", "--json"]);
      const link = ["environment", "link", peer.origin, "--access", "read-only"];
      const linked = await t3.ok([...link, "--pairing-code", credential]);
      const [, label, id] = /^Linked (.+) \((\S+)\) with /m.exec(linked) ?? [];
      expect(id !== undefined, "t3 environment link names the environment", linked);
      const plain = (text) =>
        text
          .replaceAll(id, "<PEER_ENV>")
          .replaceAll(peer.origin, "<PEER>")
          .replaceAll(label, "<LABEL>");
      record("link", plain(linked));
      record("codeOnlyOnce", plain(await t3.refused([...link, "--pairing-code", credential])));
      record("list", plain(await t3.ok(["environment", "list"])));
      const { links } = unwrapExit(await client.request("peerLinks.list", {}), "peerLinks.list");
      expectEqual(
        links.map(({ environmentId, access }) => [environmentId, access]),
        [[id, "read-only"]],
        "The links that the running server shows",
      );
      record("unlink", plain(await t3.ok(["environment", "unlink", id])));
      record("afterUnlink", await t3.ok(["environment", "list"]));
      const left = await there.json(["auth", "session", "list", "--json"]);
      record("sessionsLeftThere", left.length);
    } finally {
      await peer.stop();
      await allow(client, false);
    }
  },
};

/** Neither program is a standalone `t3`, so it only says so: nothing is installed. */
const install = {
  name: "command-install",
  async run({ backend }, record) {
    const t3 = commandsOf(backend, { home: false });
    // Node keeps its compiled code in the user's cache folder.
    const files = () =>
      NodeFS.readdirSync(t3.user, { recursive: true })
        .filter((file) => !/^\.cache(?:$|[\\/])/u.test(file))
        .toSorted();
    const before = files();
    record("help", await t3.ok(["install", "--help"]));
    record("refused", await t3.refused(["install"]));
    record("unknownOption", await t3.refused(["install", "--nope"]));
    expectEqual(files(), before, "The files of the user after t3 install");
  },
};

export const commandFlows = [project, thread, theme, status, pair, environment, install];
