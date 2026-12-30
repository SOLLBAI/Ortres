// `t3 start` for a user whose data is still in `~/.t3`: it moves to `~/.ortres`, the threads are
// there, and the old path leads to them. Nothing starts unless the user's home is a made-up one.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { commandsOf, madeUpUser, requireMadeUpHome } from "./commands.mjs";
import {
  killTree,
  makeGitRepository,
  offlineEnv,
  reservePort,
  sanitizedEnv,
  sleep,
  waitForRuntime,
} from "./harness.mjs";
import { nodeServers, witnessNode } from "./node-witness.mjs";
import { expect, expectEqual } from "./thread-flows.mjs";
import { isQuiet, storedThreads } from "./thread-tables.mjs";

const WITHOUT_NODE = "without-node";
const TITLES = ["First", "Second", "Third"];

/** `--wait` ends with the run, while the worker may still capture its checkpoint. */
async function untilQuiet(home, threadIds) {
  const deadline = Date.now() + 60_000;
  while (!isQuiet(home, threadIds)) {
    if (Date.now() > deadline) throw new Error("The old server did not finish its work");
    await sleep(50);
  }
}

/** `t3 start` with no home named. */
async function startAlone(t3, server, repoRoot) {
  const { tmp } = server;
  const isWithoutNode = server.backend === WITHOUT_NODE;
  const env = { ...t3.env, ...(isWithoutNode ? witnessNode(tmp, t3.env) : {}) };
  requireMadeUpHome(env, tmp);
  const [program, ...first] = t3.program;
  const port = await reservePort();
  const flags = ["--port", String(port), "--host", "127.0.0.1", "--no-browser"];
  const child = NodeChildProcess.spawn(program, [...first, "start", ...flags], {
    cwd: repoRoot,
    env,
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
    detached: NodePath.sep !== "\\",
  });
  let logs = "";
  const append = (data) => (logs = `${logs}${data}`.slice(-20_000));
  child.stdout.on("data", append);
  child.stderr.on("data", append);
  const ended = new Promise((resolve) => child.once("exit", resolve));
  const stop = async () => {
    killTree(child);
    const isEnded = await Promise.race([ended.then(() => true), sleep(15_000)]);
    if (isEnded !== true) throw new Error("The started server did not stop");
    const seen = isWithoutNode ? nodeServers(tmp, []) : [];
    if (seen.length > 0) throw new Error(`A Node server ran: ${seen.join("; ")}`);
  };
  try {
    const { origin } = await Promise.race([
      waitForRuntime(NodePath.join(t3.user, ".ortres"), 60_000),
      ended.then((code) => {
        throw new Error(`t3 start ended with ${code}`);
      }),
    ]);
    expectEqual(new URL(origin).port, String(port), "The port of the started server");
  } catch (error) {
    await stop();
    throw new Error(`t3 start did not serve ~/.ortres\n${logs}`, { cause: error });
  }
  return { logs: () => logs, stop };
}

export const homeMoveFlow = {
  name: "start-moves-old-home",
  async run({ backend: shared, repoRoot, startPeer }, record) {
    const isWithoutNode = shared.backend === WITHOUT_NODE;
    const old = await startPeer({
      ...(isWithoutNode ? {} : { backend: "node" }),
      prepare(tmp) {
        const { env } = madeUpUser(tmp);
        requireMadeUpHome(sanitizedEnv({ ...offlineEnv(tmp), ...env }), tmp);
        return { env };
      },
    });
    const { tmp } = old;
    let isStopped = false;
    let started;
    try {
      const folder = makeGitRepository(NodePath.join(tmp, "shop"));
      const beside = commandsOf(old, repoRoot);
      await beside.ok(["project", "add", folder]);
      for (const title of TITLES) {
        const options = ["--provider", "devReplay", "--model", "multi-turn", "--wait"];
        await beside.ok([
          "thread",
          "start",
          folder,
          `Hello ${title}`,
          "--title",
          title,
          ...options,
        ]);
      }
      const before = storedThreads(old.home);
      expectEqual(before.length, TITLES.length, "The threads in the old home");
      // Work that is left runs again at the next start and makes its thread the newest one,
      // also between two of the lists below.
      await untilQuiet(
        old.home,
        before.map(({ id }) => id),
      );
      await old.stop({ keep: true });
      isStopped = true;

      const t3 = commandsOf(old, repoRoot, { home: false });
      const [legacy, home] = [".t3", ".ortres"].map((name) => NodePath.join(t3.user, name));
      NodeFS.renameSync(old.home, legacy);
      NodeFS.rmSync(NodePath.join(legacy, "userdata", "server-runtime.json"), { force: true });
      expect(!NodeFS.existsSync(home), "Only ~/.t3 is there before the start", home);

      started = await startAlone(t3, old, repoRoot);
      record("isLink", NodeFS.lstatSync(legacy).isSymbolicLink());
      expectEqual(
        NodeFS.realpathSync.native(legacy),
        NodeFS.realpathSync.native(home),
        "Where the old path leads",
      );
      expectEqual(storedThreads(home), before, "The threads in the new home");
      expectEqual(storedThreads(legacy), before, "The threads by the old path");

      const list = ["thread", "list", "--project", folder, "--json"];
      const listed = await t3.json(list);
      // A server that stops ends the sessions of all threads at once, so which of them is
      // the newest differs from run to run; compare them by title.
      record(
        "threads",
        listed
          .map(({ title, status }) => ({ title, status }))
          .toSorted((left, right) => left.title.localeCompare(right.title)),
      );
      expectEqual(await t3.json(list, { named: legacy }), listed, "The threads by the old path");
      const { threadId } = listed.find(({ title }) => title === TITLES[0]);
      record("show", await t3.ok(["thread", "show", threadId]));
      record("send", await t3.ok(["thread", "send", threadId, "Still there?", "--wait"]));
      record(
        "said",
        started
          .logs()
          .split("\n")
          .filter((line) => /\bMoved\b/.test(line))
          .map((line) => line.trim().replaceAll(old.tmp, "<TMP>")),
      );
    } finally {
      if (!isStopped) await old.stop({ keep: true });
      await started?.stop();
      NodeFS.rmSync(tmp, { recursive: true, force: true, maxRetries: 5 });
    }
  },
};
