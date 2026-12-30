#!/usr/bin/env node
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { acpImportFlow } from "./acp-import-flow.mjs";
import { acpImportTurnFlow } from "./acp-import-turn-flow.mjs";
import { antigravityFlow } from "./antigravity-flow.mjs";
import { claudeDailyFlows } from "./claude-daily-flow.mjs";
import { claudeFlow } from "./claude-flow.mjs";
import { takeRefused } from "./closed-world.mjs";
import { codexFlow, codexLimitFlow } from "./codex-flow.mjs";
import { commandFlows } from "./command-flows.mjs";
import { connectLinkFlow } from "./connect-link-flow.mjs";
import { flows as sharedFlows } from "./flows.mjs";
import { forwardedFlows } from "./forwarded-flows.mjs";
import { historyImportFlow } from "./history-import-flow.mjs";
import { mcpHtmlToolsFlow } from "./mcp-html-tools-flow.mjs";
import { describeMemory, describeSplits, measure } from "./memory.mjs";
import { noNameFlow } from "./noname-flow.mjs";
import { previewProfilesFlow } from "./preview-profiles-flow.mjs";
import {
  createNormalizer,
  createPathMask,
  deepEqual,
  NoTakeover,
  replayModels,
  SignInShut,
  sleep,
  startBackend,
} from "./harness.mjs";
import { homeMoveFlow } from "./home-move-flow.mjs";
import { hostTokenFlow } from "./host-token-flow.mjs";
import { linkThreadsFlow } from "./link-threads-flow.mjs";
import { liveFlows } from "./live-flows.mjs";
import { authDpopFlow } from "./auth-dpop-flow.mjs";
import { authCrashFlow } from "./auth-crash-flow.mjs";
import { authMtlsFlow } from "./auth-mtls-flow.mjs";
import { authPairingFlow } from "./auth-pairing-flow.mjs";
import { authRevocationFlow } from "./auth-revocation-flow.mjs";
import { authServerFlow } from "./auth-server-flow.mjs";
import { mcpEndpointFlow } from "./mcp-endpoint-flow.mjs";
import { mcpEnvironmentToolsFlow } from "./mcp-environment-tools-flow.mjs";
import { mcpFlow } from "./mcp-flow.mjs";
import { mcpPreviewToolsFlow } from "./mcp-preview-tools-flow.mjs";
import { mcpProtocolFlow } from "./mcp-protocol-flow.mjs";
import { mcpScheduleToolsFlow } from "./mcp-schedule-tools-flow.mjs";
import { mcpThreadToolsFlow } from "./mcp-thread-tools-flow.mjs";
import { mcpTeamToolsFlow } from "./mcp-team-tools-flow.mjs";
import { mcpWorkflowToolsFlow } from "./mcp-workflow-tools-flow.mjs";
import { projectDoorsFlow } from "./project-doors-flow.mjs";
import { providerFlows } from "./provider-flows.mjs";
import { scheduledFlow } from "./scheduled-flow.mjs";
import { settingsOwnersFlows } from "./settings-owners-flow.mjs";
import { desktopUpdateFlow, serviceUpdateFlow } from "./self-update-flow.mjs";
import { smokeFlows } from "./smoke-flow.mjs";
import { socketE2eeFlow } from "./socket-e2ee-flow.mjs";
import { teamFlow } from "./team-flow.mjs";
import { threadFlows } from "./thread-flows.mjs";
import { unfinishedEffects } from "./thread-tables.mjs";
import { gaps, judge, WITHOUT_NODE_STATES } from "./without-node-states.mjs";
import { workflowDefinitionsFlow } from "./workflow-definitions-flow.mjs";
import { workflowFlow } from "./workflow-flow.mjs";

const JS_HELPER_FLOWS = new Set([
  "cursor-turns",
  "muse-turns",
  "mcp-workflow-tools",
  "workflow-definitions",
  "workflow-flow",
]);
const codexFlows = new Set([codexFlow, codexLimitFlow]);
const flows = [
  ...smokeFlows,
  ...sharedFlows,
  ...codexFlows,
  claudeFlow,
  ...claudeDailyFlows,
  ...providerFlows,
  antigravityFlow,
  noNameFlow,
  acpImportFlow,
  acpImportTurnFlow,
  projectDoorsFlow,
  mcpFlow,
  mcpEndpointFlow,
  mcpProtocolFlow,
  mcpScheduleToolsFlow,
  mcpThreadToolsFlow,
  mcpTeamToolsFlow,
  mcpEnvironmentToolsFlow,
  mcpWorkflowToolsFlow,
  mcpPreviewToolsFlow,
  ...liveFlows,
  authPairingFlow,
  authRevocationFlow,
  authDpopFlow,
  authServerFlow,
  authCrashFlow,
  authMtlsFlow,
  linkThreadsFlow,
  connectLinkFlow,
  socketE2eeFlow,
  scheduledFlow,
  ...settingsOwnersFlows,
  serviceUpdateFlow,
  desktopUpdateFlow,
  ...forwardedFlows,
  historyImportFlow,
  mcpHtmlToolsFlow,
  previewProfilesFlow,
  hostTokenFlow,
  ...threadFlows,
  workflowFlow,
  workflowDefinitionsFlow,
  teamFlow,
  ...commandFlows,
  homeMoveFlow,
];
const scriptDir = NodePath.dirname(NodeURL.fileURLToPath(import.meta.url));
const repoRoot = NodePath.resolve(scriptDir, "../../..");

function parseArgs(argv) {
  const options = {
    backend: "both",
    ortresd: undefined,
    flows: undefined,
    part: undefined,
    verbose: false,
    keep: false,
    rustOrchestrator: false,
    rustAuth: false,
    memory: false,
    memoryLong: false,
    out: undefined,
    startupTimeoutMs: 60_000,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--backend") {
      options.backend = argv[++index];
    } else if (arg === "--ortresd") {
      options.ortresd = NodePath.resolve(argv[++index]);
    } else if (arg === "--flows") {
      options.flows = argv[++index]
        .split(",")
        .map((name) => name.trim())
        .filter((name) => name.length > 0);
    } else if (arg === "--part") {
      const [, part, parts] = /^([1-9]\d*)\/([1-9]\d*)$/.exec(argv[++index]) ?? [];
      if (part === undefined || Number(part) > Number(parts)) {
        throw new Error(`--part must be like 1/2 (got ${argv[index]})`);
      }
      options.part = { index: Number(part) - 1, count: Number(parts) };
    } else if (arg === "--out") {
      options.out = NodePath.resolve(argv[++index]);
    } else if (arg === "--startup-timeout-ms") {
      options.startupTimeoutMs = Number(argv[++index]);
    } else if (arg === "--verbose") {
      options.verbose = true;
    } else if (arg === "--rust-orchestrator") {
      options.rustOrchestrator = true;
    } else if (arg === "--rust-auth") {
      options.rustAuth = true;
    } else if (arg === "--node-entry") {
      options.nodeEntry = NodePath.resolve(argv[++index]);
    } else if (arg === "--memory") {
      options.memory = true;
    } else if (arg === "--memory-long") {
      Object.assign(options, { memory: true, memoryLong: true });
    } else if (arg === "--states") {
      options.states = true;
    } else if (arg === "--keep") {
      options.keep = true;
    } else if (arg === "--help" || arg === "-h") {
      options.help = true;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return options;
}

function defaultOrtresdPath() {
  const executable = NodePath.sep === "\\" ? "ortresd.exe" : "ortresd";
  const candidates = [
    NodePath.join(repoRoot, "rust/target/release", executable),
    NodePath.join(repoRoot, "rust/target/debug", executable),
  ];
  return candidates.find((candidate) => NodeFS.existsSync(candidate)) ?? candidates[0];
}

/** The smoke flows belong to the servers without Node, and with `--part` to a run of their own. */
function selectedFlows({ flows: names, part, backend }) {
  if (names === undefined) {
    const withSmoke = part === undefined && BACKENDS[backend]?.includes(WITHOUT_NODE);
    return flows.filter((flow) => withSmoke || flow.smoke !== true);
  }
  const selected = flows.filter((flow) => names.includes(flow.name));
  const missing = names.filter((name) => !selected.some((flow) => flow.name === name));
  if (missing.length > 0) throw new Error(`Unknown flow(s): ${missing.join(", ")}`);
  return selected;
}

function replacementList(backend) {
  return [
    ["TMP", backend.tmp],
    ["HOME", backend.home],
    ["USER_HOME", NodeOS.homedir()],
    ["REPO", repoRoot],
  ];
}

function formatJson(value) {
  return JSON.stringify(value, null, 2);
}

/** The entries of `left` that `right` lacks, however often each comes. */
function withoutEqual(left, right) {
  const rest = right.map((value) => JSON.stringify(value));
  return left.filter((value) => {
    const index = rest.indexOf(JSON.stringify(value));
    if (index !== -1) rest.splice(index, 1);
    return index === -1;
  });
}

function describeMismatch(left, right, trail = "") {
  if (deepEqual(left, right)) return [];
  if (
    left !== null &&
    right !== null &&
    typeof left === "object" &&
    typeof right === "object" &&
    !Array.isArray(left) &&
    !Array.isArray(right)
  ) {
    const lines = [];
    const leftKeys = Object.keys(left);
    const rightKeys = Object.keys(right);
    for (const key of [...new Set([...leftKeys, ...rightKeys])].sort()) {
      const next = trail.length === 0 ? key : `${trail}.${key}`;
      if (!(key in left)) {
        lines.push(`${next}: missing on Node, present on ortresd: ${formatJson(right[key])}`);
      } else if (!(key in right)) {
        lines.push(`${next}: present on Node, missing on ortresd: ${formatJson(left[key])}`);
      } else {
        lines.push(...describeMismatch(left[key], right[key], next));
      }
    }
    return lines;
  }
  if (Array.isArray(left) && Array.isArray(right)) {
    const [onNode, onOrtresd] = [withoutEqual(left, right), withoutEqual(right, left)];
    if (left.length === right.length && onNode.length > 0 && onNode.length < left.length) {
      return onNode.flatMap((value, index) =>
        describeMismatch(value, onOrtresd[index], `${trail}[${left.indexOf(value)}]`),
      );
    }
    if (left.length !== right.length) {
      return [
        `${trail}: array length ${left.length} on Node vs ${right.length} on ortresd`,
        `${trail}: only on Node ${formatJson(onNode).slice(0, 3000)}`,
        `${trail}: only on ortresd ${formatJson(onOrtresd).slice(0, 3000)}`,
      ];
    }
    const lines = [];
    for (let index = 0; index < left.length; index += 1) {
      lines.push(...describeMismatch(left[index], right[index], `${trail}[${index}]`));
    }
    return lines;
  }
  return [`${trail || "<root>"}: Node ${formatJson(left)} vs ortresd ${formatJson(right)}`];
}

/** ortresd with `ORTRES_RUST_ORCHESTRATOR`, beside the ortresd that leaves the threads to Node. */
const THREADS_BACKEND = "ortresd-threads";
const WITHOUT_NODE = "without-node";
/** What each `--backend` runs, in this order. Without Node comes first, as what it says is new. */
const BACKENDS = {
  both: ["node", "ortresd"],
  "both-without-node": [WITHOUT_NODE, "node"],
  node: ["node"],
  ortresd: ["ortresd"],
  t3: ["t3"],
  desktop: ["desktop"],
  [WITHOUT_NODE]: [WITHOUT_NODE],
};
/** Most flows would wait forever for an answer that never comes, and hide the ones after them. */
/** Where the server looks for the newest fx and Muse whenever it refreshes them. Never reached. */
const VERSION_HOSTS = new Set(["releases.fx.sh:443", "api.meta.ai:443"]);
const FLOW_LIMIT_MS = 8 * 60_000;
const LONG_MEMORY_LIMIT_MS = 25 * 60_000;

function runsOn(flow, backendName, { rustAuth, rustOrchestrator, backend }) {
  const state = WITHOUT_NODE_STATES[flow.name]?.state;
  if (backendName === WITHOUT_NODE) return state !== "not applicable";
  // Node has nothing to be compared with there.
  if (backend === "both-without-node" && state !== undefined && state !== "runs") return false;
  // ortresd serves mTLS only when it signs clients in, and the desktop app runs Node alone for it.
  if (flow.mtls && backendName !== "node" && (!rustAuth || backendName === "desktop")) return false;
  if (backendName === "node") return flow.ortresdOnly !== true;
  if (flow.nodeKeepsThreads && rustOrchestrator) return false;
  return backendName !== THREADS_BACKEND || flow.threads === true || codexFlows.has(flow);
}

/** Outside the repository, where a program of Node would count as its server. */
function buildJsHelper() {
  const outDir = NodeFS.realpathSync.native(
    NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-scenarios-js-helper-")),
  );
  process.on("exit", () => NodeFS.rmSync(outDir, { recursive: true, force: true }));
  NodeChildProcess.execFileSync(
    process.execPath,
    [NodePath.join(repoRoot, "apps/server/scripts/build-js-helper.ts"), "--out", outDir],
    { cwd: repoRoot, stdio: ["ignore", "ignore", "inherit"], windowsHide: true },
  );
  return NodePath.join(outDir, "ortres-js-helper.mjs");
}

async function runBackend(backendName, options, flowList) {
  const ortresdPath = options.ortresd ?? defaultOrtresdPath();
  if (backendName !== "node" && !NodeFS.existsSync(ortresdPath)) {
    throw new Error(
      `ortresd binary not found at ${ortresdPath}. Build it with "cargo build --release -p ortresd" in rust/ or pass --ortresd <path>.`,
    );
  }
  const withoutNode = backendName === WITHOUT_NODE;
  const needsJsHelper = withoutNode && flowList.some(({ name }) => JS_HELPER_FLOWS.has(name));
  const jsHelper = needsJsHelper ? buildJsHelper() : undefined;
  const nodeSeen = new Set();
  let nodeRan = false;
  const takeNodeSeen = () => {
    nodeRan ||= nodeSeen.size > 0;
    const seen = [...nodeSeen].join("; ");
    nodeSeen.clear();
    return seen;
  };
  const refused = new Set();
  const started = [];
  const start = async (extra = {}) => {
    const asked = extra.backend ?? backendName;
    if (withoutNode && ["t3", "desktop"].includes(asked)) {
      throw new Error(`A server started as ${asked} is a Node server`);
    }
    const isOrtresd = asked === THREADS_BACKEND || asked === "ortresd";
    const made = await startBackend({
      rustOrchestrator: options.rustOrchestrator || backendName === THREADS_BACKEND,
      rustAuth: options.rustAuth,
      repoRoot,
      ortresdPath,
      nodeEntry: options.nodeEntry,
      verbose: options.verbose,
      keep: options.keep,
      startupTimeoutMs: options.startupTimeoutMs,
      nodeSeen,
      refused,
      jsHelper,
      ...extra,
      backend: isOrtresd ? (withoutNode ? WITHOUT_NODE : "ortresd") : asked,
    });
    started.push(made);
    return made;
  };
  let backend;
  let gaveUp = false;
  let replacements = replacementList({});
  let maskPaths = createPathMask(replacements);
  const shared = new Map();
  const results = [];
  const memory = [];
  const noteMemory = options.memory
    ? (when, server) => {
        const measured = measure(server);
        memory.push({ when, ...measured });
        console.log(`[${backendName}] MEMORY ${when}: ${describeMemory(measured)}`);
        for (const line of describeSplits(measured)) console.log(`[${backendName}]   ${line}`);
      }
    : undefined;
  /**
   * The server that the flows share. It starts after the flows that show whether one does. With
   * Node only one that a late flow took along is replaced, so that a crash still shows.
   */
  const share = async () => {
    const isLost = (withoutNode || gaveUp) && backend !== undefined && !backend.isRunning();
    if (backend !== undefined && !isLost) return;
    gaveUp = false;
    const { tmp, token } = backend ?? {};
    backend = await start({ tmp, token });
    await replayModels(backend.client);
    replacements = replacementList(backend);
    maskPaths = createPathMask(replacements);
  };
  let unusable;
  try {
    for (const flow of flowList) {
      if (flow.smoke !== true && unusable === undefined) {
        try {
          await share();
        } catch (error) {
          const isFirst = backend === undefined && !withoutNode;
          if (isFirst || error instanceof SignInShut) throw error;
          unusable = String(error?.stack ?? error);
          console.error(
            `[${backendName}] The server of the other flows does not start: ${unusable}`,
          );
        }
      }
      if (flow.smoke !== true && unusable !== undefined) {
        results.push({ name: flow.name, ok: false, steps: [], error: unusable });
        continue;
      }
      const before = started.length;
      const began = Date.now();
      refused.clear();
      const steps = [];
      // It numbers the ids, and not every backend runs the same flows before this one.
      const normalize = createNormalizer(replacements);
      const record = (step, value) => {
        steps.push({ step, value: normalize(value) });
      };
      let over = false;
      const startInFlow = async (extra) => {
        if (over) throw new Error("The flow was given up");
        const made = await start(extra);
        if (!over) return made;
        await made.stop({ keep: extra?.tmp !== undefined, hard: true });
        throw new Error("The flow was given up");
      };
      // `startPeer` is a second server of the same kind, for the flow to stop.
      const context = {
        backend,
        client: backend?.client,
        home: backend?.home,
        shared,
        repoRoot,
        maskPaths,
        noteMemory,
        memoryLong: options.memoryLong,
        startPeer: startInFlow,
        async restart({ nodeAlone }) {
          const { tmp, token } = backend;
          await backend.stop({ keep: true });
          backend = await startInFlow({ tmp, token, ...(nodeAlone ? { backend: "node" } : {}) });
          Object.assign(context, { backend, client: backend.client });
        },
      };
      try {
        const limit = options.memoryLong ? LONG_MEMORY_LIMIT_MS : FLOW_LIMIT_MS;
        await inTime(flow.run(context, record), limit, async () => {
          over = true;
          gaveUp = true;
          const left = started.slice(before).filter((server) => server.isRunning());
          for (const server of new Set([...left, backend ?? []].flat())) {
            try {
              await server.stop({ keep: server === backend, hard: true });
            } catch (error) {
              console.error(`[${backendName}] A server of ${flow.name} did not stop: ${error}`);
            }
          }
        });
        const node = withoutNode ? takeNodeSeen() : "";
        if (node !== "") throw new Error(`A Node server ran: ${node}`);
        const hosts = takeRefused().filter((host) => !VERSION_HOSTS.has(host));
        if (hosts.length > 0) throw new Error(`It asked for another host: ${hosts.join(", ")}`);
        results.push({ name: flow.name, ok: true, steps });
        const took = Math.round((Date.now() - began) / 1000);
        console.log(`[${backendName}] PASS ${flow.name} (${steps.length} steps, ${took} s)`);
      } catch (error) {
        if (error instanceof SignInShut) throw error;
        const message = normalize(String(error?.stack ?? error));
        if (withoutNode) for (const one of backend?.refusals(began) ?? []) refused.add(one);
        results.push({ name: flow.name, ok: false, steps, error: message, refused: [...refused] });
        console.log(`[${backendName}] FAIL ${flow.name}: ${message.split("\n")[0]}`);
        if (withoutNode) {
          const node = takeNodeSeen();
          if (node !== "") console.log(`  A Node server ran: ${node}`);
          if (refused.size > 0) console.log(`  Refused without Node: ${[...refused].join("; ")}`);
        }
        if (options.verbose && backend !== undefined) {
          console.error(message);
          console.error(`At ${new Date().toISOString()} the server still has:`);
          for (const line of [...unfinishedEffects(backend.home), ...backend.processes()]) {
            console.error(`  ${line}`);
          }
          const log = NodePath.join(backend.home, "userdata", "logs", "server.ndjson");
          if (NodeFS.existsSync(log)) {
            console.error("The end of the server's log:");
            const lines = NodeFS.readFileSync(log, "utf8").trimEnd().split("\n");
            for (const line of lines.slice(-60)) console.error(`  ${line.slice(0, 600)}`);
          }
        }
      }
    }
  } finally {
    await backend?.stop();
  }
  // The servers of the flows were looked at when they stopped, the shared one is only now.
  const node = takeNodeSeen();
  if (node !== "") console.log(`[${backendName}] A Node server ran: ${node}`);
  if (withoutNode && !nodeRan) {
    const count = started.filter((server) => server.backend === WITHOUT_NODE).length;
    console.log(`[${backendName}] No Node server ran behind any of ${count} ortresd.`);
  }
  return { results, memory, nodeRan };
}

/** Waits for a flow no longer than the limit, after which `giveUp` ends its servers. */
async function inTime(flow, limitMs, giveUp) {
  const late = Symbol("late");
  let timer;
  const limit = new Promise((resolve) => {
    timer = setTimeout(resolve, limitMs, late);
  });
  const first = await Promise.race([flow, limit]).finally(() => clearTimeout(timer));
  if (first !== late) return;
  flow.catch(() => {});
  await giveUp();
  // What the flow still had open ends with its servers.
  await sleep(1000);
  throw new Error(`The flow was not over after ${limitMs / 60_000} minutes`);
}

/** What each flow showed without Node, against its line in `without-node-states.mjs`. */
function reportWithoutNode({ results, nodeRan }, comparisons, flowList) {
  console.log("\nWithout Node:");
  let ok = !nodeRan;
  if (nodeRan) console.log("  A Node server ran behind ortresd, so what passes proves nothing.");
  for (const { name } of flowList) {
    const line = WITHOUT_NODE_STATES[name];
    if (line?.state === "not applicable") {
      console.log(`  NOT APPLICABLE ${name}: ${line.why}`);
      continue;
    }
    const { error, refused = [], ...result } = results.find((entry) => entry.name === name);
    const comparison = comparisons.find((entry) => entry.flow === name);
    const verdict =
      result.ok && comparison?.comparable === false
        ? { ok: false, says: "FAIL on Node alone" }
        : judge(line, result.ok ? (comparison?.differences ?? []) : [error, ...refused]);
    if (!verdict.ok) ok = false;
    console.log(`  ${name}: ${verdict.says}`);
  }
  for (const gap of gaps(flows.map((flow) => flow.name))) {
    ok = false;
    console.log(`  ${gap}`);
  }
  return ok;
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.help) {
    console.log(
      [
        "Usage: node rust/tools/scenarios/run.mjs [options]",
        "",
        "Options:",
        `  --backend ${Object.keys(BACKENDS).join("|")}`,
        "                                Servers to run (default: both, node and ortresd)",
        "  --ortresd <path>              Path to the ortresd binary",
        "  --node-entry <path>           Run a built Node server, not apps/server/src/bin.ts",
        "  --flows a,b                   Run only the named flows",
        "  --part 1/2                    Run only this part of the flows",
        "  --out <file>                  Write the normalized results as JSON",
        "  --rust-orchestrator           Let ortresd run the threads of all flows, or fail",
        "  --rust-auth                   Let ortresd sign clients in, or fail",
        "  --memory                      Print the memory of Ortres during the smoke flows",
        "  --memory-long                 Also after 5 minutes idle, and with 50 threads more",
        "  --states                      List what each flow does without Node, and run nothing",
        "  --verbose                     Print server logs and stack traces",
        "  --keep                        Keep temporary data directories",
      ].join("\n"),
    );
    return 0;
  }
  if (options.states) {
    for (const { name } of flows) {
      const { state, why } = WITHOUT_NODE_STATES[name] ?? { state: "has no line" };
      console.log(`${name}: ${state}${why === undefined ? "" : ` (${why})`}`);
    }
    return gaps(flows.map((flow) => flow.name)).length === 0 ? 0 : 1;
  }
  if (!Object.hasOwn(BACKENDS, options.backend)) {
    const names = Object.keys(BACKENDS).join(", ");
    throw new Error(`--backend must be one of ${names} (got ${options.backend})`);
  }
  if (options.rustAuth && !BACKENDS[options.backend].some((name) => name !== "node")) {
    throw new Error("--rust-auth needs a backend with ortresd: Node alone would prove nothing");
  }
  // Every nth flow, as slow ones of a kind are listed together.
  const flowList = selectedFlows(options).filter(
    (_, index) => options.part === undefined || index % options.part.count === options.part.index,
  );
  const backendNames = BACKENDS[options.backend];

  const results = {};
  const memory = {};
  let withoutNode;
  for (const backendName of backendNames) {
    const runnable = flowList.filter((flow) => runsOn(flow, backendName, options));
    console.log(`Running ${runnable.length} scenario flow(s) against ${backendName}...`);
    const ran = await runBackend(backendName, options, runnable);
    results[backendName] = ran.results;
    memory[backendName] = ran.memory;
    if (backendName === WITHOUT_NODE) withoutNode = ran;
  }
  const threadFlowList = flowList.filter((flow) => runsOn(flow, THREADS_BACKEND, options));
  if (backendNames.includes("ortresd") && !options.rustOrchestrator && threadFlowList.length > 0) {
    console.log(`Running ${threadFlowList.length} scenario flow(s) against ${THREADS_BACKEND}...`);
    try {
      const ran = await runBackend(THREADS_BACKEND, options, threadFlowList);
      results[THREADS_BACKEND] = ran.results;
    } catch (error) {
      if (!(error instanceof NoTakeover)) throw error;
      const reason = error.reason ?? "this ortresd does not know ORTRES_RUST_ORCHESTRATOR";
      console.log(
        `[${THREADS_BACKEND}] SKIPPED, not tested: ortresd did not take over the threads (${reason}).`,
      );
    }
  }

  const comparisons = [];
  // The flows without Node are judged by their lines, at the end.
  const isJudged = (backendName) => backendName === WITHOUT_NODE;
  let failed = Object.entries(results).some(
    ([backendName, flowResults]) => !isJudged(backendName) && flowResults.some(({ ok }) => !ok),
  );
  for (const [backendName, flowResults] of Object.entries(results)) {
    if (backendName === "node" || results.node === undefined) continue;
    for (const rust of flowResults) {
      const node = results.node.find((entry) => entry.name === rust.name);
      if (node === undefined) continue;
      const comparable = node.ok && rust.ok;
      const equal = comparable && deepEqual(node.steps, rust.steps);
      if (!equal && !isJudged(backendName)) failed = true;
      const differences = [];
      if (comparable && !equal) {
        const nodeSteps = new Map(node.steps.map((entry) => [entry.step, entry.value]));
        const rustSteps = new Map(rust.steps.map((entry) => [entry.step, entry.value]));
        for (const step of new Set([...nodeSteps.keys(), ...rustSteps.keys()])) {
          differences.push(...describeMismatch(nodeSteps.get(step), rustSteps.get(step), step));
        }
      }
      comparisons.push({ flow: rust.name, backend: backendName, comparable, equal, differences });
    }
  }

  for (const backendName of new Set(comparisons.map((comparison) => comparison.backend))) {
    console.log(`\nComparison (Node vs ${backendName}):`);
    for (const comparison of comparisons.filter((entry) => entry.backend === backendName)) {
      if (comparison.equal) {
        console.log(`  PASS ${comparison.flow}: outputs match`);
        continue;
      }
      console.log(
        `  FAIL ${comparison.flow}: ${comparison.comparable ? "outputs differ" : "a backend failed"}`,
      );
      for (const line of comparison.differences.slice(0, 40)) console.log(`    ${line}`);
      if (comparison.differences.length > 40) {
        console.log(`    ... ${comparison.differences.length - 40} more difference(s)`);
      }
    }
  }

  if (withoutNode !== undefined && !reportWithoutNode(withoutNode, comparisons, flowList)) {
    failed = true;
  }
  if (options.memory) {
    console.log("\nMemory of Ortres without the agents:");
    for (const [backendName, measured] of Object.entries(memory)) {
      for (const one of measured) {
        console.log(`  ${backendName} ${one.when}: ${describeMemory(one)}`);
        for (const line of describeSplits(one)) console.log(`    ${line}`);
      }
    }
  }

  if (options.out !== undefined) {
    NodeFS.mkdirSync(NodePath.dirname(options.out), { recursive: true });
    NodeFS.writeFileSync(
      options.out,
      `${formatJson({ repoRoot, backend: options.backend, results, comparisons, memory })}\n`,
    );
    console.log(`\nWrote results to ${options.out}`);
  }

  if (failed) {
    console.error("\nScenario suite FAILED.");
    return 1;
  }
  console.log(
    `\nScenario suite passed${backendNames.length === 2 ? " on both backends with matching outputs" : ""}.`,
  );
  return 0;
}

main()
  .then((code) => process.exit(code))
  .catch((error) => {
    console.error(error instanceof SignInShut ? error.message : (error?.stack ?? error));
    process.exit(1);
  });
