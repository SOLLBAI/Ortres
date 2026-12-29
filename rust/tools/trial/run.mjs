/**
 * Tries `ortresd --without-node` on a copy of a home, beside Node on a second copy. The source is
 * only read. See README.md for what is held back in the copies.
 */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { isSignInTaken, SignInShut, sleep, startBackend } from "../scenarios/harness.mjs";
import { headOf } from "../scenarios/old-database.mjs";
import { measure } from "../scenarios/memory.mjs";
import { afterwards, backupDatabase, holdBack, inventory } from "./database.mjs";
import { checkFolders, Refusal } from "./folders.mjs";
import { fillHome, heldEnvironment } from "./home.mjs";
import { chooseSample, differences, isAllThere, nameOf, readAll } from "./read.mjs";

const REPO_ROOT = NodePath.resolve(import.meta.dirname, "../../..");
/** The copy, two homes made of it, and what an upgrade writes beside each. */
const ROOM = 5;

const USAGE = `Usage: node rust/tools/trial/run.mjs --source <home> --target <empty folder> [options]

  --source <home>       The Ortres home to copy, such as ~/.ortres. It is only read.
  --target <folder>     An empty or new folder for the copies and the report
  --ortresd <path>      A build of ortresd in which sign-in is open. Without it only Node runs.
  --node-entry <path>   Run a built Node server, not apps/server/src/bin.ts
  --with-secrets        Copy the secrets too, but for those of Connect, links and the server itself
  --sample <n>          How many threads to compare in full (default: 25)
  --idle <seconds>      How long to wait before the idle memory is measured (default: 60)
  --keep                Keep the copies, which hold every message, and the logs of the servers`;

/** The threads that an ortresd skipped in its recovery, by the ids that its log names. */
function skippedThreads(home, threads) {
  const logs = NodePath.join(home, "userdata", "logs");
  if (!NodeFS.existsSync(logs)) return [];
  const lines = NodeFS.readdirSync(logs)
    .filter((name) => name.startsWith("server.ndjson"))
    .flatMap((name) => NodeFS.readFileSync(NodePath.join(logs, name), "utf8").split("\n"))
    .filter((line) => /could not be recovered|skipped thread/i.test(line));
  return threads.filter((id) => lines.some((line) => line.includes(id)));
}

async function tryServer({ backend, folder, database, options, source, sample, nowhere }) {
  const home = NodePath.join(folder, "home");
  const secrets = fillHome({
    source: options.source,
    home,
    database,
    withSecrets: options.withSecrets,
  });
  const file = NodePath.join(home, "userdata", "statev2.sqlite");
  const environment = heldEnvironment(folder);
  const report = { secrets, steps: {} };
  const since = Date.now();
  let running;
  /** The server is there once it has written its address down. */
  const start = async () => {
    const began = Date.now();
    const address = NodePath.join(home, "userdata", "server-runtime.json");
    let listening;
    const watching = setInterval(() => {
      const stat = NodeFS.statSync(address, { throwIfNoEntry: false });
      if (stat !== undefined && stat.mtimeMs >= began) {
        listening = Math.round(stat.mtimeMs - began);
        clearInterval(watching);
      }
    }, 20);
    try {
      running = await startBackend({
        backend,
        repoRoot: REPO_ROOT,
        ortresdPath: options.ortresd,
        nodeEntry: options.nodeEntry,
        tmp: folder,
        keep: true,
        startupTimeoutMs: 30 * 60_000,
        nodeSeen: options.nodeSeen,
        prepare: () => ({ settings: null, env: environment }),
      });
    } finally {
      clearInterval(watching);
      report.steps[listening === undefined ? "notListening" : "listening"] = true;
    }
    return { listeningMs: listening, signedInMs: Date.now() - began };
  };
  const stop = async () => {
    const stopping = running;
    running = undefined;
    if (options.keep) {
      NodeFS.appendFileSync(NodePath.join(folder, "server-output.txt"), stopping.logs(), {
        mode: 0o600,
      });
    }
    await stopping.stop({ keep: true });
  };
  try {
    report.start = { first: await start() };
    const head = headOf(file);
    report.upgrade = { from: source.head, to: head };
    await stop();
    report.start.second = await start();
    if (head !== source.head) {
      report.upgrade.aboutMs = report.start.first.listeningMs - report.start.second.listeningMs;
    }
    await sleep(options.idle * 1000);
    report.memory = { idle: measure(running) };
    const read = await readAll(running.client, source, new Set(sample));
    report.memory.loaded = measure(running);
    Object.assign(report, read.report);
    report.signsInItself = isSignInTaken(home);
    await stop();
    report.byItself = afterwards(file, nowhere, since);
    report.ok =
      isAllThere(read.report) &&
      report.byItself.realFolders === 0 &&
      !Object.hasOwn(report.byItself.effects, "provider-turn.start");
    return { report, contents: read.contents };
  } catch (error) {
    report.ok = false;
    report.failed = error instanceof SignInShut ? "SignInShut" : nameOf(error);
    if (options.keep) {
      NodeFS.appendFileSync(NodePath.join(folder, "server-output.txt"), `${error?.stack}\n`, {
        mode: 0o600,
      });
    }
    return { report, contents: new Map() };
  } finally {
    await running?.stop({ keep: true }).catch(() => {});
    delete report.steps;
    report.skippedThreads = skippedThreads(home, source.threads);
  }
}

/** Runs the trial and answers its report, which holds counts and ids alone. */
export async function trial(given) {
  const options = { sample: 25, idle: 60, ...given };
  const { source, target } = checkFolders(options);
  options.source = source;
  const database = NodePath.join(source, "userdata", "statev2.sqlite");
  const size = ["", "-wal"].reduce(
    (sum, suffix) =>
      sum + (NodeFS.statSync(database + suffix, { throwIfNoEntry: false })?.size ?? 0),
    0,
  );
  NodeFS.mkdirSync(target, { recursive: true, mode: 0o700 });
  const { bavail, bsize } = NodeFS.statfsSync(target);
  if (bavail * bsize < size * ROOM) {
    throw new Refusal(`the target needs ${Math.ceil((size * ROOM) / 1024 ** 2)} MiB free`);
  }
  const work = NodePath.join(target, "copies");
  const nowhere = NodePath.join(target, "nowhere");
  NodeFS.mkdirSync(work, { mode: 0o700 });
  try {
    const copy = NodePath.join(work, "statev2.sqlite");
    const began = Date.now();
    await backupDatabase(database, copy);
    const copyMs = Date.now() - began;
    const held = inventory(copy);
    const report = {
      source: {
        databaseBytes: size,
        migration: held.head,
        copyMs,
        waitingForImport: held.waitingForImport,
        unfinished: held.unfinished,
      },
      heldBack: holdBack(copy, nowhere),
      servers: {},
    };
    const busy = new Set([...held.unfinished, ...held.waitingForImport]);
    const sample = chooseSample(held.messages, busy, options.sample);
    const backends = options.ortresd === undefined ? ["node"] : ["node", "without-node"];
    const contents = {};
    options.nodeSeen = new Set();
    for (const backend of backends) {
      const folder = NodePath.join(work, backend);
      NodeFS.mkdirSync(folder, { mode: 0o700 });
      const tried = await tryServer({
        backend,
        folder,
        database: copy,
        options,
        source: held,
        sample,
        nowhere,
      });
      report.servers[backend] = tried.report;
      contents[backend] = tried.contents;
    }
    report.sample = { threads: sample.length };
    if (backends.length === 2) {
      report.servers["without-node"].nodeServersBehindIt = options.nodeSeen.size;
      report.sample.different = differences(contents.node, contents["without-node"]);
    }
    report.ok =
      Object.values(report.servers).every(({ ok }) => ok) &&
      options.nodeSeen.size === 0 &&
      (report.sample.different ?? []).length === 0;
    NodeFS.writeFileSync(
      NodePath.join(target, "report.json"),
      `${JSON.stringify(report, null, 2)}\n`,
      { mode: 0o600 },
    );
    return report;
  } finally {
    if (!options.keep) {
      NodeFS.rmSync(work, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
    }
  }
}

async function main() {
  const { values } = NodeUtil.parseArgs({
    options: {
      source: { type: "string" },
      target: { type: "string" },
      ortresd: { type: "string" },
      "node-entry": { type: "string" },
      "with-secrets": { type: "boolean" },
      sample: { type: "string" },
      idle: { type: "string" },
      keep: { type: "boolean" },
      help: { type: "boolean" },
    },
  });
  if (values.help || values.source === undefined || values.target === undefined) {
    console.log(USAGE);
    return values.help ? 0 : 2;
  }
  const number = (name) => {
    if (values[name] === undefined) return {};
    if (!/^\d+$/.test(values[name])) throw new Refusal(`--${name} takes a whole number`);
    return { [name]: Number(values[name]) };
  };
  console.log(
    values["with-secrets"]
      ? "The secrets are copied too, but for those of Connect, links and the server itself."
      : "No secrets are copied. --with-secrets copies them.",
  );
  const report = await trial({
    source: values.source,
    target: values.target,
    ...(values.ortresd === undefined ? {} : { ortresd: NodePath.resolve(values.ortresd) }),
    ...(values["node-entry"] === undefined
      ? {}
      : { nodeEntry: NodePath.resolve(values["node-entry"]) }),
    withSecrets: values["with-secrets"] === true,
    keep: values.keep === true,
    ...number("sample"),
    ...number("idle"),
  });
  console.log(JSON.stringify(report, null, 2));
  if (values.keep) console.log("The copies stay in the target. They hold every message.");
  return report.ok ? 0 : 1;
}

if (import.meta.main) {
  process.exitCode = await main().catch((error) => {
    // Another error can name folders or quote rows, and this output may be passed on.
    console.error(
      error instanceof Refusal ? `Refused: ${error.message}` : `Failed: ${nameOf(error)}`,
    );
    return 2;
  });
}
