#!/usr/bin/env node
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { claudeFlow } from "./claude-flow.mjs";
import { codexFlow } from "./codex-flow.mjs";
import { flows as sharedFlows } from "./flows.mjs";
import { createNormalizer, deepEqual, startBackend } from "./harness.mjs";

const flows = [...sharedFlows, codexFlow, claudeFlow];
const scriptDir = NodePath.dirname(NodeURL.fileURLToPath(import.meta.url));
const repoRoot = NodePath.resolve(scriptDir, "../../..");

function parseArgs(argv) {
  const options = {
    backend: "both",
    ortresd: undefined,
    flows: undefined,
    verbose: false,
    keep: false,
    rustOrchestrator: false,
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
    } else if (arg === "--out") {
      options.out = NodePath.resolve(argv[++index]);
    } else if (arg === "--startup-timeout-ms") {
      options.startupTimeoutMs = Number(argv[++index]);
    } else if (arg === "--verbose") {
      options.verbose = true;
    } else if (arg === "--rust-orchestrator") {
      options.rustOrchestrator = true;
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

function describeMismatch(left, right, trail = "") {
  if (deepEqual(left, right)) return [];
  if (
    left !== null &&
    right !== null &&
    typeof left === "object" &&
    typeof right === "object" &&
    !Array.isArray(left) !== !Array.isArray(right)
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
    if (left.length !== right.length) {
      return [
        `${trail}: array length ${left.length} on Node vs ${right.length} on ortresd`,
        `${trail}: Node ${formatJson(left).slice(0, 400)}`,
        `${trail}: ortresd ${formatJson(right).slice(0, 400)}`,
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

const runsOn = (flow, backendName) => backendName === "ortresd" || flow.ortresdOnly !== true;

async function runBackend(backendName, options, flowList) {
  const ortresdPath = options.ortresd ?? defaultOrtresdPath();
  if (backendName === "ortresd" && !NodeFS.existsSync(ortresdPath)) {
    throw new Error(
      `ortresd binary not found at ${ortresdPath}. Build it with "cargo build --release -p ortresd" in rust/ or pass --ortresd <path>.`,
    );
  }
  const start = (extra = {}) =>
    startBackend({
      backend: backendName,
      repoRoot,
      ortresdPath,
      verbose: options.verbose,
      keep: options.keep,
      rustOrchestrator: options.rustOrchestrator,
      startupTimeoutMs: options.startupTimeoutMs,
      ...extra,
    });
  const backend = await start();
  const normalize = createNormalizer(replacementList(backend));
  const shared = new Map();
  const results = [];
  try {
    for (const flow of flowList) {
      const steps = [];
      const record = (step, value) => {
        steps.push({ step, value: normalize(value) });
      };
      // `startPeer` is a second server of the same kind, for the flow to stop.
      const context = { backend, client: backend.client, shared, repoRoot, startPeer: start };
      try {
        await flow.run(context, record);
        results.push({ name: flow.name, ok: true, steps });
        console.log(`[${backendName}] PASS ${flow.name} (${steps.length} steps)`);
      } catch (error) {
        const message = normalize(String(error?.stack ?? error));
        results.push({ name: flow.name, ok: false, steps, error: message });
        console.log(`[${backendName}] FAIL ${flow.name}: ${message.split("\n")[0]}`);
        if (options.verbose) console.error(message);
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
        "  --backend both|node|ortresd   Servers to run (default: both)",
        "  --ortresd <path>              Path to the ortresd binary",
        "  --flows a,b                   Run only the named flows",
        "  --out <file>                  Write the normalized results as JSON",
        "  --rust-orchestrator           Let ortresd run the threads (ORTRES_RUST_ORCHESTRATOR)",
        "  --verbose                     Print server logs and stack traces",
        "  --keep                        Keep temporary data directories",
      ].join("\n"),
    );
    return 0;
  }
  if (!["both", "node", "ortresd"].includes(options.backend)) {
    throw new Error(`--backend must be both, node, or ortresd (got ${options.backend})`);
  }
  const flowList = selectedFlows(options.flows);
  const backendNames = options.backend === "both" ? ["node", "ortresd"] : [options.backend];

  const results = {};
  for (const backendName of backendNames) {
    const runnable = flowList.filter((flow) => runsOn(flow, backendName));
    console.log(`Running ${runnable.length} scenario flow(s) against ${backendName}...`);
    results[backendName] = await runBackend(backendName, options, runnable);
  }

  const comparisons = [];
  let failed = false;
  for (const flow of flowList) {
    const flowBackends = backendNames.filter((backendName) => runsOn(flow, backendName));
    for (const backendName of flowBackends) {
      const result = results[backendName].find((entry) => entry.name === flow.name);
      if (result === undefined || !result.ok) failed = true;
    }
    if (flowBackends.length === 2) {
      const node = results.node.find((entry) => entry.name === flow.name);
      const rust = results.ortresd.find((entry) => entry.name === flow.name);
      const comparable = node?.ok === true && rust?.ok === true;
      const equal = comparable && deepEqual(node.steps, rust.steps);
      if (!equal) failed = true;
      let differences = [];
      if (comparable && !equal) {
        const nodeSteps = new Map(node.steps.map((entry) => [entry.step, entry.value]));
        const rustSteps = new Map(rust.steps.map((entry) => [entry.step, entry.value]));
        for (const step of new Set([...nodeSteps.keys(), ...rustSteps.keys()])) {
          if (!deepEqual(nodeSteps.get(step), rustSteps.get(step))) {
            differences.push(...describeMismatch(nodeSteps.get(step), rustSteps.get(step), step));
          }
        }
      }
      comparisons.push({
        flow: flow.name,
        comparable,
        equal,
        differences,
      });
    }
  }

  if (backendNames.length === 2) {
    console.log("\nComparison (Node vs ortresd):");
    for (const comparison of comparisons) {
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
