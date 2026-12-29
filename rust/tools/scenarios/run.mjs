#!/usr/bin/env node
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { acpImportFlow } from "./acp-import-flow.mjs";
import { antigravityFlow } from "./antigravity-flow.mjs";
import { claudeDailyFlows } from "./claude-daily-flow.mjs";
import { claudeFlow } from "./claude-flow.mjs";
import { codexFlow, codexLimitFlow } from "./codex-flow.mjs";
import { connectLinkFlow } from "./connect-link-flow.mjs";
import { flows as sharedFlows } from "./flows.mjs";
import { forwardedFlows } from "./forwarded-flows.mjs";
import { historyImportFlow } from "./history-import-flow.mjs";
import { mcpHtmlToolsFlow } from "./mcp-html-tools-flow.mjs";
import { previewProfilesFlow } from "./preview-profiles-flow.mjs";
import {
  createNormalizer,
  createPathMask,
  deepEqual,
  NoTakeover,
  startBackend,
} from "./harness.mjs";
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
import { desktopUpdateFlow, serviceUpdateFlow } from "./self-update-flow.mjs";
import { socketE2eeFlow } from "./socket-e2ee-flow.mjs";
import { teamFlow } from "./team-flow.mjs";
import { threadFlows } from "./thread-flows.mjs";
import { unfinishedEffects } from "./thread-tables.mjs";
import { workflowDefinitionsFlow } from "./workflow-definitions-flow.mjs";
import { workflowFlow } from "./workflow-flow.mjs";

const codexFlows = new Set([codexFlow, codexLimitFlow]);
const flows = [
  ...sharedFlows,
  ...codexFlows,
  claudeFlow,
  ...claudeDailyFlows,
  ...providerFlows,
  antigravityFlow,
  acpImportFlow,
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

function selectedFlows(names) {
  if (names === undefined) return flows;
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

function runsOn(flow, backendName, { rustAuth }) {
  // ortresd serves mTLS only when it signs clients in, and the desktop app runs Node alone for it.
  if (flow.mtls && backendName !== "node" && (!rustAuth || backendName === "desktop")) return false;
  if (backendName === "node") return flow.ortresdOnly !== true;
  return backendName !== THREADS_BACKEND || flow.threads === true || codexFlows.has(flow);
}

async function runBackend(backendName, options, flowList) {
  const ortresdPath = options.ortresd ?? defaultOrtresdPath();
  if (backendName !== "node" && !NodeFS.existsSync(ortresdPath)) {
    throw new Error(
      `ortresd binary not found at ${ortresdPath}. Build it with "cargo build --release -p ortresd" in rust/ or pass --ortresd <path>.`,
    );
  }
  const start = (extra = {}) =>
    startBackend({
      backend: backendName === THREADS_BACKEND ? "ortresd" : backendName,
      rustOrchestrator: options.rustOrchestrator || backendName === THREADS_BACKEND,
      rustAuth: options.rustAuth,
      repoRoot,
      ortresdPath,
      verbose: options.verbose,
      keep: options.keep,
      startupTimeoutMs: options.startupTimeoutMs,
      ...extra,
    });
  let backend = await start();
  const replacements = replacementList(backend);
  const maskPaths = createPathMask(replacements);
  const shared = new Map();
  const results = [];
  try {
    for (const flow of flowList) {
      const steps = [];
      // It numbers the ids, and not every backend runs the same flows before this one.
      const normalize = createNormalizer(replacements);
      const record = (step, value) => {
        steps.push({ step, value: normalize(value) });
      };
      // `startPeer` is a second server of the same kind, for the flow to stop.
      const context = {
        backend,
        client: backend.client,
        home: backend.home,
        shared,
        repoRoot,
        maskPaths,
        startPeer: start,
        async restart({ nodeAlone }) {
          const { tmp, token } = backend;
          await backend.stop({ keep: true });
          backend = await start({ tmp, token, ...(nodeAlone ? { backend: "node" } : {}) });
          Object.assign(context, { backend, client: backend.client });
        },
      };
      try {
        await flow.run(context, record);
        results.push({ name: flow.name, ok: true, steps });
        console.log(`[${backendName}] PASS ${flow.name} (${steps.length} steps)`);
      } catch (error) {
        const message = normalize(String(error?.stack ?? error));
        results.push({ name: flow.name, ok: false, steps, error: message });
        console.log(`[${backendName}] FAIL ${flow.name}: ${message.split("\n")[0]}`);
        if (options.verbose) {
          console.error(message);
          console.error(`At ${new Date().toISOString()} the server still has:`);
          for (const line of [...unfinishedEffects(backend.home), ...backend.processes()]) {
            console.error(`  ${line}`);
          }
        }
      }
    }
  } finally {
    await backend.stop();
  }
  return results;
}

async function main() {
  const options = parseArgs(process.argv.slice(2));
  if (options.help) {
    console.log(
      [
        "Usage: node rust/tools/scenarios/run.mjs [options]",
        "",
        "Options:",
        "  --backend both|node|ortresd|t3|desktop  Servers to run (default: both, node and ortresd)",
        "  --ortresd <path>              Path to the ortresd binary",
        "  --flows a,b                   Run only the named flows",
        "  --part 1/2                    Run only this part of the flows",
        "  --out <file>                  Write the normalized results as JSON",
        "  --rust-orchestrator           Let ortresd run the threads of all flows, or fail",
        "  --rust-auth                   Let ortresd sign clients in, or fail",
        "  --verbose                     Print server logs and stack traces",
        "  --keep                        Keep temporary data directories",
      ].join("\n"),
    );
    return 0;
  }
  if (!["both", "node", "ortresd", "t3", "desktop"].includes(options.backend)) {
    throw new Error(
      `--backend must be both, node, ortresd, t3, or desktop (got ${options.backend})`,
    );
  }
  if (options.rustAuth && options.backend === "node") {
    throw new Error("--rust-auth needs a backend with ortresd: Node alone would prove nothing");
  }
  // Every nth flow, as slow ones of a kind are listed together.
  const flowList = selectedFlows(options.flows).filter(
    (_, index) => options.part === undefined || index % options.part.count === options.part.index,
  );
  const backendNames = options.backend === "both" ? ["node", "ortresd"] : [options.backend];

  const results = {};
  for (const backendName of backendNames) {
    const runnable = flowList.filter((flow) => runsOn(flow, backendName, options));
    console.log(`Running ${runnable.length} scenario flow(s) against ${backendName}...`);
    results[backendName] = await runBackend(backendName, options, runnable);
  }
  const threadFlowList = flowList.filter((flow) => runsOn(flow, THREADS_BACKEND, options));
  if (backendNames.includes("ortresd") && !options.rustOrchestrator && threadFlowList.length > 0) {
    console.log(`Running ${threadFlowList.length} scenario flow(s) against ${THREADS_BACKEND}...`);
    try {
      results[THREADS_BACKEND] = await runBackend(THREADS_BACKEND, options, threadFlowList);
    } catch (error) {
      if (!(error instanceof NoTakeover)) throw error;
      const reason = error.reason ?? "this ortresd does not know ORTRES_RUST_ORCHESTRATOR";
      console.log(
        `[${THREADS_BACKEND}] SKIPPED, not tested: ortresd did not take over the threads (${reason}).`,
      );
    }
  }

  const comparisons = [];
  let failed = Object.values(results).some((flowResults) => flowResults.some(({ ok }) => !ok));
  for (const [backendName, flowResults] of Object.entries(results)) {
    if (backendName === "node" || results.node === undefined) continue;
    for (const rust of flowResults) {
      const node = results.node.find((entry) => entry.name === rust.name);
      if (node === undefined) continue;
      const comparable = node.ok && rust.ok;
      const equal = comparable && deepEqual(node.steps, rust.steps);
      if (!equal) failed = true;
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

  if (options.out !== undefined) {
    NodeFS.mkdirSync(NodePath.dirname(options.out), { recursive: true });
    NodeFS.writeFileSync(
      options.out,
      `${formatJson({ repoRoot, backend: options.backend, results, comparisons })}\n`,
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
    console.error(error?.stack ?? error);
    process.exit(1);
  });
