// Records every call that `pullRequestWatch.test.ts` makes of `pullRequestWatch.ts`, and calls on
// made-up watches, with what Node answers. From a checkout with dependencies installed, run:
//   node rust/fixtures/golden/pull_request_watch/record.mts
import * as fs from "node:fs";
import { registerHooks } from "node:module";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

type Any = any;
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../..");
const folder = path.join(root, "apps/server/src/orchestration-v2");
const real = pathToFileURL(path.join(folder, "pullRequestWatch.ts")).href;
const test = pathToFileURL(path.join(folder, "pullRequestWatch.test.ts")).href;
const node = await import(real);

const lines = new Map<string, true>();
const record = (call: string, input: Any, answer: Any) => {
  lines.set(JSON.stringify({ call, ...input, answer }), true);
  return answer;
};
const recorded = {
  PULL_REQUEST_WATCH_WAKE_LIMIT: node.PULL_REQUEST_WATCH_WAKE_LIMIT,
  evaluatePullRequestWatch: (watch: Any, detail: Any, remarks: Any, now: number) => {
    const input = { watch, detail, remarks, now };
    return record("evaluate", input, node.evaluatePullRequestWatch(watch, detail, remarks, now));
  },
  pullRequestWatchMessage: (input: Any) => {
    const { next: _next, ...report } = input.report;
    return record(
      "message",
      { input: { ...input, report } },
      node.pullRequestWatchMessage(input),
    );
  },
  pullRequestWatchEndMessage: (input: Any) =>
    record("end", { input }, node.pullRequestWatchEndMessage(input)),
};

// The cases run at once and assert nothing: Node's own test run does that.
const nothing: Any = new Proxy(() => undefined, { get: () => () => undefined });
const it: Any = (_name: string, run: () => void) => run();
it.each = (rows: Any[]) => (_name: string, run: (...row: Any[]) => void) => {
  for (const row of rows) run(...(Array.isArray(row) ? row : [row]));
};
const describe = (_name: string, run: () => void) => run();
Object.assign(globalThis, { recorder: { recorded, vitest: { assert: nothing, describe, it } } });
const shim = (name: string, values: object) =>
  `data:text/javascript,${encodeURIComponent(
    Object.keys(values)
      .map((key) => `export const ${key} = globalThis.recorder.${name}.${key};`)
      .join("\n"),
  )}`;
registerHooks({
  resolve(specifier, context, next) {
    if (context.parentURL === test) {
      const url =
        specifier === "@effect/vitest"
          ? shim("vitest", { assert: 0, describe: 0, it: 0 })
          : specifier === "./pullRequestWatch.ts"
            ? shim("recorded", recorded)
            : undefined;
      if (url !== undefined) return { url, format: "module", shortCircuit: true };
    }
    return next(specifier, context);
  },
});
await import(test);

// Watches that go on for many reads of a pull request that changes at random.
let state = 20_261_228;
const random = (below: number) => {
  state = (Math.imul(state, 1_103_515_245) + 12_345) >>> 0;
  return Math.floor((state / 2 ** 32) * below);
};
const pick = <T,>(values: readonly T[]): T => values[random(values.length)]!;
const chance = (percent: number) => random(100) < percent;
const START = Date.parse("2026-10-02T12:00:00.123Z");
const at = (ms: number) => new Date(ms).toISOString();
const runUrl = (id: number) => `https://github.com/o/r/actions/runs/${id}`;
const STATUSES = ["pending", "success", "success", "failure", "cancelled", "skipped", "neutral"];
const URLS = [
  null,
  runUrl(1),
  `${runUrl(1)}/job/7`,
  `${runUrl(2)}/job/8`,
  `https://x/actions/runs/3/actions/runs/4?check=1`,
  "https://GitHub.com/o/r/Actions/Runs/5",
  "https://ci.example/test",
];
const check = (): Any => ({
  name: pick(["lint", "test", "e2e", "docs", "bot"]),
  status: chance(12) ? "action-required" : pick(STATUSES),
  description: null,
  url: pick(URLS),
  ...(chance(40) ? { required: chance(60) } : {}),
  ...(chance(6) ? { placeholder: true } : {}),
});
const remark = (id: number, ms: number): Any => ({
  id: `remark-${id}`,
  kind: pick(["issue-comment", "review-comment", "review"]),
  author: chance(10)
    ? null
    : { login: pick(["agent-user", "Reviewer", "coderabbitai[bot]"]), name: null, avatarUrl: null },
  body: pick([
    "",
    "Please  rename\nthis.",
    "<b>Bold</b> and `<i>code</i>`",
    "y".repeat(random(260)),
    "<!-- This is an auto-generated reply by CodeRabbit -->\n<summary>✅ Actions performed</summary>\n\nReview triggered.",
  ]),
  createdAt: at(ms),
  ...(chance(25) ? { editedAt: at(ms + random(600_000)) } : {}),
  url: chance(80) ? `https://github.com/o/r/pull/1#${id}` : null,
  path: chance(50) ? "src/index.ts" : null,
  reviewState: chance(20) ? pick(["approved", "commented"]) : null,
});
for (let walk = 0; walk < 20; walk += 1) {
  let watch: Any = {
    startedAt: at(START),
    headSha: null,
    failedChecks: [],
    passed: false,
    passedChecks: [],
    remarksThrough: at(START),
    remarkIds: [],
    conflicting: false,
    wakes: 0,
    ...(chance(70) ? { awaitingBaseline: "all" } : {}),
    ...(chance(50) ? { checksPending: chance(50) } : {}),
    ...(chance(30) ? { until: "merged" } : {}),
  };
  let now = START;
  let head = 1;
  let checks = Array.from({ length: random(5) }, check);
  const remarks: Any[] = [];
  const wakes: Any[] = [];
  for (let read = 0; read < 12; read += 1) {
    now += pick([1_000, 120_000, 450_000, 929_500]);
    if (chance(12)) head += 1;
    if (chance(12)) checks = Array.from({ length: random(5) }, check);
    checks = checks.map((old) => (chance(35) ? { ...old, status: check().status } : old));
    if (chance(30)) remarks.push(remark(remarks.length, now - random(120_000)));
    const detail: Any = {
      capabilities: { checksAlwaysReport: walk % 3 !== 0 },
      ...(chance(92) ? { headSha: `${head}`.repeat(10) } : {}),
      checks: chance(6) ? [] : checks,
      mergeability: pick(["mergeable", "mergeable", "conflicting", "unknown"]),
      ...(chance(80) ? { viewer: "Agent-User" } : {}),
      author: chance(50) ? { login: "reviewer", name: null, avatarUrl: null } : null,
      ...(chance(50) ? { rebaseRequired: chance(40) } : {}),
      ...(chance(25)
        ? {
            mergeQueueRemoval: {
              id: `removal-${random(3)}`,
              removedAt: at(START + pick([-5_000, -123, 60_000])),
              reason: pick([null, "CI failed", "merged"]),
            },
          }
        : {}),
    };
    const report = recorded.evaluatePullRequestWatch(
      watch,
      detail,
      chance(10) ? null : [...remarks],
      now,
    );
    if (report.changes.length > 0) {
      const input = { number: walk + 1, url: "https://github.com/o/r/pull/1", baseBranch: "main" };
      const { headSha } = report.next;
      wakes.push(recorded.pullRequestWatchMessage({ ...input, headSha, report }));
    }
    // As the watch comes back from the store.
    watch = JSON.parse(JSON.stringify(report.next));
  }
  if (wakes.length > 0) {
    const some = wakes.slice(0, 4);
    record("combine", { wakes: some }, node.combinePullRequestWatchWakes(some));
  }
}

const output = [...lines.keys()];
fs.writeFileSync(path.join(here, "node.jsonl"), `${output.join("\n")}\n`);
console.log(`${output.length} cases`);
