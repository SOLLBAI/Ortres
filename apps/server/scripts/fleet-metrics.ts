// Fleet load test: starts a throwaway server, launches N threads on a fake multi-session
// ACP agent and samples private memory and CPU per process bucket. Run from apps/server:
//   node scripts/fleet-metrics.ts --threads 1000 --launch-concurrency 32 --turn-seconds 180
// --ui is the app's RAM budget test: build web and ortres (build:bundle) first.
import * as NodeNet from "node:net";
import * as NodeOS from "node:os";
import * as NodeUtil from "node:util";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeHttpClient from "@effect/platform-node/NodeHttpClient";
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as NetService from "@ortres/shared/Net";
import { fromJsonStringPretty } from "@ortres/shared/schemaJson";
import * as Clock from "effect/Clock";
import * as Console from "effect/Console";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { GlobalFlag } from "effect/cli";
import { HttpClient } from "effect/http";
import { ChildProcess, ChildProcessSpawner } from "effect/process";

import { withThreadTools } from "../src/cli/thread.ts";
import { fleetBudgetFailures, uiBudgetFailures } from "./fleetBudget.ts";
import { FLEET_DEFAULTS, fleetWaitPlan, idleTimeoutMsEnv } from "./fleetTiming.ts";
import { measureUi } from "./fleetUi.ts";

const { values: flags } = NodeUtil.parseArgs({
  options: {
    threads: { type: "string", default: `${FLEET_DEFAULTS.threads}` },
    "launch-concurrency": { type: "string", default: `${FLEET_DEFAULTS.launchConcurrency}` },
    "turn-seconds": { type: "string", default: `${FLEET_DEFAULTS.turnSeconds}` },
    "chunk-ms": { type: "string", default: `${FLEET_DEFAULTS.chunkMs}` },
    "idle-seconds": { type: "string", default: `${FLEET_DEFAULTS.idleSeconds}` },
    "idle-timeout-seconds": { type: "string", default: `${FLEET_DEFAULTS.idleTimeoutSeconds}` },
    "open-seconds": { type: "string", default: `${FLEET_DEFAULTS.openSeconds}` },
    "release-grace-seconds": { type: "string", default: `${FLEET_DEFAULTS.releaseGraceSeconds}` },
    "settle-seconds": { type: "string", default: `${FLEET_DEFAULTS.settleSeconds}` },
    "sample-ms": { type: "string", default: `${FLEET_DEFAULTS.sampleMs}` },
    out: { type: "string" },
    harness: { type: "string", default: "fake-acp" },
    ui: { type: "boolean", default: false },
    running: { type: "string", default: "10" },
  },
});
const threads = Number(flags.threads);
const launchConcurrency = Number(flags["launch-concurrency"]);
const turnSeconds = Number(flags["turn-seconds"]);
const chunkMs = Number(flags["chunk-ms"]);
const timing = {
  idleTimeoutSeconds: Number(flags["idle-timeout-seconds"]),
  openSeconds: Number(flags["open-seconds"]),
  releaseGraceSeconds: Number(flags["release-grace-seconds"]),
  settleSeconds: Number(flags["settle-seconds"]),
};
const cores = NodeOS.cpus().length;
const harness = flags.harness;
const ui = flags.ui;
const runningThreads = ui ? Math.min(Number(flags.running), threads) : threads;

class FleetError extends Schema.TaggedError<FleetError>()("FleetError", {
  message: Schema.String,
}) {}

const Budget = Schema.Struct({
  baseMB: Schema.Number,
  perRunningThreadMB: Schema.Number,
  cpuPercent: Schema.Number,
  ui: Schema.Struct({ rendererMB: Schema.Number, backendMB: Schema.Number }),
});
const ProjectList = Schema.Struct({
  projects: Schema.Array(Schema.Struct({ id: Schema.String })),
});
const PairingLink = Schema.Struct({ pairUrl: Schema.String });
const Descriptor = Schema.Struct({ environmentId: Schema.String });
const Launched = Schema.Struct({ threadId: Schema.String, runId: Schema.NullOr(Schema.String) });

const encodeJson = Schema.encodeSync(Schema.fromJsonString(Schema.Unknown));
const encodePretty = Schema.encodeEffect(fromJsonStringPretty(Schema.Unknown));
const mb = (bytes: number) => Math.round(bytes / 1048576);

const freePort = Effect.callback<number>((resume) => {
  const probe = NodeNet.createServer().listen(0, "127.0.0.1", () => {
    const address = probe.address();
    probe.close(() =>
      resume(Effect.succeed(typeof address === "object" && address !== null ? address.port : 0)),
    );
  });
});

const exec = Effect.fn("fleet.exec")(function* (
  program: string,
  args: ReadonlyArray<string>,
  options: { readonly cwd?: string; readonly env?: Record<string, string> } = {},
) {
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const child = yield* spawner.spawn(
    ChildProcess.make(program, [...args], {
      ...(options.cwd === undefined ? {} : { cwd: options.cwd }),
      ...(options.env === undefined ? {} : { env: options.env, extendEnv: false }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }),
  );
  const [stdout, stderr, exitCode] = yield* Effect.all(
    [
      Stream.mkString(Stream.decodeText(child.stdout)),
      Stream.mkString(Stream.decodeText(child.stderr)),
      child.exitCode,
    ],
    { concurrency: "unbounded" },
  );
  if (exitCode !== 0) {
    return yield* new FleetError({
      message: `${program} ${args.slice(0, 2).join(" ")} exited ${exitCode}: ${stderr.slice(-600)}`,
    });
  }
  return stdout;
}, Effect.scoped);

interface Proc {
  readonly pid: number;
  readonly ppid: number;
  readonly bucket: string;
  readonly privateBytes: number;
  readonly cpuSeconds: number;
}

const bucketOf = (name: string, isFakeAgent: boolean) =>
  isFakeAgent ? "agent" : name.replace(/\.exe$/i, "").toLowerCase();

// Command lines are only tested for the fake agent, never printed: they can hold secrets.
const WINDOWS_PROCESS_TABLE =
  "Get-CimInstance Win32_Process | ForEach-Object { '{0}|{1}|{2}|{3}|{4}|{5}' -f $_.ProcessId,$_.ParentProcessId,$_.PrivatePageCount,($_.KernelModeTime+$_.UserModeTime),$_.Name,([string]$_.CommandLine -match 'fake-acp-agent') }";

const readProcessTable = Effect.gen(function* () {
  if ((yield* HostProcess.Platform) === "win32") {
    const text = yield* exec("powershell", ["-NoProfile", "-Command", WINDOWS_PROCESS_TABLE]);
    return text
      .split(/\r?\n/)
      .filter((line) => line.length > 0)
      .map((line): Proc => {
        const [pid, ppid, privateBytes, cpu, name, fake] = line.split("|");
        return {
          pid: Number(pid),
          ppid: Number(ppid),
          bucket: bucketOf(name ?? "", fake === "True"),
          privateBytes: Number(privateBytes),
          cpuSeconds: Number(cpu) / 1e7,
        };
      });
  }
  const text = yield* exec("ps", ["-eo", "pid=,ppid=,rss=,time=,args="]);
  return text
    .split("\n")
    .filter((line) => line.trim().length > 0)
    .map((line): Proc => {
      const [pid, ppid, rss, time, ...args] = line.trim().split(/\s+/);
      const cpuSeconds = (time ?? "0")
        .split(/[-:]/)
        .map(Number)
        .reduce((total, part) => total * 60 + part, 0);
      return {
        pid: Number(pid),
        ppid: Number(ppid),
        bucket: bucketOf(
          (args[0] ?? "").split("/").at(-1) ?? "",
          args.join(" ").includes("fake-acp-agent"),
        ),
        privateBytes: Number(rss) * 1024,
        cpuSeconds,
      };
    });
});

const treeOf = (table: ReadonlyArray<Proc>, rootPid: number) => {
  const inTree = new Set([rootPid]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const proc of table) {
      if (!inTree.has(proc.pid) && inTree.has(proc.ppid)) {
        inTree.add(proc.pid);
        grew = true;
      }
    }
  }
  return table
    .filter((proc) => inTree.has(proc.pid))
    .map((proc) => (proc.pid === rootPid ? { ...proc, bucket: "backend" } : proc));
};

interface PhaseStats {
  samples: number;
  peakTotalMB: number;
  peakByBucketMB: Record<string, number>;
  peakProcessesByBucket: Record<string, number>;
  cpuPercentSum: number;
  peakCpuPercent: number;
  peakActiveStreams: number;
}
const emptyStats = (): PhaseStats => ({
  samples: 0,
  peakTotalMB: 0,
  peakByBucketMB: {},
  peakProcessesByBucket: {},
  cpuPercentSum: 0,
  peakCpuPercent: 0,
  peakActiveStreams: 0,
});

const LlmStats = Schema.Struct({
  streams: Schema.Number,
  active: Schema.Number,
  completed: Schema.Number,
});
const readLlmStats = (url: string) =>
  HttpClient.HttpClient.pipe(
    Effect.flatMap((http) => http.get(url)),
    Effect.flatMap((response) => response.text),
    Effect.flatMap(Schema.decodeEffect(Schema.fromJsonString(LlmStats))),
  );

const makeSampler = Effect.fn("fleet.makeSampler")(function* (
  rootPid: number,
  llmStatsUrl: string | undefined,
) {
  const phase = yield* Ref.make("idle");
  const phases = new Map<string, PhaseStats>();
  let previous: { at: number; cpu: Map<number, number> } | undefined;
  const sample = Effect.gen(function* () {
    const tree = treeOf(yield* readProcessTable, rootPid);
    const at = yield* Clock.currentTimeMillis;
    const name = yield* Ref.get(phase);
    const stats = phases.get(name) ?? emptyStats();
    phases.set(name, stats);
    const memory: Record<string, number> = {};
    const counts: Record<string, number> = {};
    const cpu = new Map<number, number>();
    let cpuDelta = 0;
    for (const proc of tree) {
      memory[proc.bucket] = (memory[proc.bucket] ?? 0) + proc.privateBytes;
      counts[proc.bucket] = (counts[proc.bucket] ?? 0) + 1;
      cpu.set(proc.pid, proc.cpuSeconds);
      cpuDelta += proc.cpuSeconds - (previous?.cpu.get(proc.pid) ?? proc.cpuSeconds);
    }
    const total = mb(Object.values(memory).reduce((sum, bytes) => sum + bytes, 0));
    stats.peakTotalMB = Math.max(stats.peakTotalMB, total);
    for (const [bucket, bytes] of Object.entries(memory)) {
      stats.peakByBucketMB[bucket] = Math.max(stats.peakByBucketMB[bucket] ?? 0, mb(bytes));
      stats.peakProcessesByBucket[bucket] = Math.max(
        stats.peakProcessesByBucket[bucket] ?? 0,
        counts[bucket] ?? 0,
      );
    }
    let percent: number | undefined;
    if (previous !== undefined) {
      percent = Math.round((cpuDelta / ((at - previous.at) / 1000) / cores) * 100);
      stats.samples += 1;
      stats.cpuPercentSum += percent;
      stats.peakCpuPercent = Math.max(stats.peakCpuPercent, percent);
    }
    previous = { at, cpu };
    let streams = "";
    if (llmStatsUrl !== undefined) {
      const llm = yield* readLlmStats(llmStatsUrl);
      stats.peakActiveStreams = Math.max(stats.peakActiveStreams, llm.active);
      streams = ` llm-open=${llm.active} llm-done=${llm.completed}`;
    }
    const buckets = Object.entries(counts)
      .map(([bucket, count]) => `${bucket}=${count}x${mb(memory[bucket] ?? 0)}MB`)
      .join(" ");
    yield* Console.error(`[${name}] total=${total}MB cpu=${percent ?? "-"}% ${buckets}${streams}`);
  }).pipe(Effect.catch((error) => Console.error(`sample failed: ${error.message}`)));
  return { phase, phases, sample };
});

const program = Effect.gen(function* () {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const spawner = yield* ChildProcessSpawner.ChildProcessSpawner;
  const platform = yield* HostProcess.Platform;
  const node = yield* HostProcess.ExecutablePath;
  const hostEnvironment = yield* HostProcess.Environment;
  const serverDir = path.resolve(import.meta.dirname, "..");
  const repoRoot = path.resolve(serverDir, "../..");
  const budget = yield* fs
    .readFileString(path.join(repoRoot, "scripts/perf/budget.json"))
    .pipe(Effect.flatMap(Schema.decodeEffect(Schema.fromJsonString(Budget))));

  const root = yield* fs.makeTempDirectoryScoped({ prefix: "t3-fleet-" });
  const project = path.join(root, "project");
  const baseDir = path.join(root, "base");
  yield* fs.makeDirectory(project);
  yield* fs.makeDirectory(path.join(baseDir, "userdata"), { recursive: true });
  yield* fs.writeFileString(path.join(project, "README.md"), "# fleet\n");
  yield* exec("git", ["init", "-q", "-b", "main"], { cwd: project });
  yield* exec("git", ["add", "."], { cwd: project });
  yield* exec(
    "git",
    ["-c", "user.email=fleet@t3.codes", "-c", "user.name=fleet", "commit", "-qm", "init"],
    { cwd: project },
  );
  const env: Record<string, string> = {};
  for (const [key, value] of Object.entries(hostEnvironment)) {
    if (value !== undefined && key !== "ORTRES_HOME") env[key] = value;
  }
  const turnEnv = {
    FLEET_CHUNK_MS: `${chunkMs}`,
    FLEET_CHUNKS: `${Math.round((turnSeconds * 1000) / chunkMs)}`,
  };
  Object.assign(env, {
    HOME: root,
    USERPROFILE: root,
    ORTRES_DEV_SEED: "0",
    OTEL_SDK_DISABLED: "true",
    T3_PROVIDER_IDLE_TIMEOUT_MS: idleTimeoutMsEnv(timing.idleTimeoutSeconds),
    ...turnEnv,
  });

  let instance: Record<string, unknown>;
  let llmStatsUrl: string | undefined;
  if (harness === "m3-native") {
    // The native host calls an LLM, so a fake OpenAI server streams its turns. It runs outside
    // the server's process tree and is not counted.
    const llm = yield* spawner.spawn(
      ChildProcess.make(node, [path.join(repoRoot, "scripts/perf/fake-llm.mjs")], {
        env: { ...env, ...turnEnv },
        extendEnv: false,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "ignore",
      }),
    );
    yield* Effect.addFinalizer(() => llm.kill().pipe(Effect.ignore));
    const llmPort = yield* llm.stdout.pipe(Stream.decodeText(), Stream.splitLines, Stream.runHead);
    if (Option.isNone(llmPort)) return yield* new FleetError({ message: "fake LLM did not start" });
    llmStatsUrl = `http://127.0.0.1:${llmPort.value.trim()}/stats`;
    Object.assign(env, {
      M3_AGENT_PROVIDER: "openai",
      M3_AGENT_BASE_URL: `http://127.0.0.1:${llmPort.value.trim()}/v1`,
      M3_AGENT_API_KEY: "sk-fleet",
      M3_AGENT_MODEL: "fleet-fake",
      M3_AGENT_HOME: path.join(root, "agent-host"),
    });
    instance = { source: "m3-native", customModels: ["fleet-fake"] };
  } else {
    instance = {
      source: "local",
      commandPath: node,
      commandArgs: [path.join(repoRoot, "scripts/perf/fake-acp-agent.mjs")],
      customModels: ["fleet-fake"],
    };
  }
  yield* fs.writeFileString(
    path.join(baseDir, "userdata/settings.json"),
    encodeJson({ providerInstances: { fleet: { driver: "acpRegistry", config: instance } } }),
  );

  // The UI budget is about what ships, so it runs the bundled server and web client.
  const bin = path.join(serverDir, ui ? "dist/bin.mjs" : "src/bin.ts");
  if (ui) {
    for (const file of [bin, path.join(repoRoot, "apps/web/dist/index.html")]) {
      if (!(yield* fs.exists(file))) {
        return yield* new FleetError({
          message: `${file} is missing. Run: vp run --filter @ortres/web build && vp run --filter ortres build:bundle`,
        });
      }
    }
  }
  // Run from the temp dir: the server's PowerShell children can drop caches into their cwd.
  const port = yield* freePort;
  const server = yield* spawner.spawn(
    ChildProcess.make(
      node,
      [bin, "serve", "--base-dir", baseDir, "--port", `${port}`, "--host", "127.0.0.1"],
      {
        cwd: root,
        env,
        extendEnv: false,
        forceKillAfter: Duration.seconds(10),
        stdin: "ignore",
        stdout: "ignore",
        stderr: "pipe",
      },
    ),
  );
  const serverPid = Number(server.pid);
  const serverLog = yield* Ref.make("");
  yield* server.stderr.pipe(
    Stream.decodeText(),
    Stream.runForEach((chunk) => Ref.update(serverLog, (text) => (text + chunk).slice(-8000))),
    Effect.ignore,
    Effect.forkScoped,
  );
  // The fake agents are grandchildren; on Windows only a tree kill reaches them.
  yield* Effect.addFinalizer(() =>
    platform === "win32"
      ? exec("taskkill", ["/PID", `${serverPid}`, "/T", "/F"]).pipe(Effect.ignore)
      : server.kill().pipe(Effect.ignore),
  );

  yield* fs.exists(path.join(baseDir, "userdata/server-runtime.json")).pipe(
    Effect.filterOrFail((ready) => ready),
    Effect.retry({ schedule: Schedule.spaced(Duration.millis(200)), times: 900 }),
    Effect.catch(() =>
      Effect.flatMap(
        Ref.get(serverLog),
        (log) => new FleetError({ message: `server did not start:\n${log}` }),
      ),
    ),
  );
  yield* exec(node, [bin, "project", "add", project, "--base-dir", baseDir], {
    cwd: root,
    env,
  });

  const sampler = yield* makeSampler(serverPid, llmStatsUrl);
  yield* sampler.sample.pipe(
    Effect.repeat(Schedule.spaced(Duration.millis(Number(flags["sample-ms"])))),
    Effect.forkScoped,
  );
  yield* Effect.sleep(Duration.seconds(ui ? 0 : Number(flags["idle-seconds"])));

  const { firstThreadId, ...fleet } = yield* withThreadTools(
    { baseDir: Option.some(baseDir), json: true },
    (tools) =>
      Effect.gen(function* () {
        const listed = yield* tools.call("t3_project_list", { cursor: 0, limit: 100 }, ProjectList);
        const projectId = listed.projects[0]?.id;
        if (projectId === undefined) return yield* new FleetError({ message: "no project" });
        yield* Ref.set(sampler.phase, "launch");
        const started = yield* Clock.currentTimeMillis;
        const results = yield* Effect.forEach(
          Array.from({ length: threads }, (_, index) => index + 1),
          (index) =>
            tools
              .call(
                "t3_thread_launch",
                {
                  projectId,
                  title: `fleet ${index}`,
                  // With --ui the threads that must not run end their turn at once.
                  message: `fleet turn ${index}${index > runningThreads ? " fleet-chunks=1" : ""}`,
                  modelSelection: { instanceId: "fleet", model: "fleet-fake" },
                },
                Launched,
              )
              .pipe(
                Effect.map((thread) => thread.threadId),
                Effect.catch((error) =>
                  Console.error(`launch ${index} failed: ${error.message}`).pipe(Effect.as(null)),
                ),
              ),
          { concurrency: launchConcurrency },
        );
        const finished = yield* Clock.currentTimeMillis;
        return {
          launched: results.filter((id) => id !== null).length,
          // The first threads are the running ones; --ui opens this one.
          firstThreadId: results[0],
          launchSeconds: Math.round((finished - started) / 100) / 10,
        };
      }),
  ).pipe(Effect.provideService(GlobalFlag.LogLevel, Option.none()));

  yield* Ref.set(sampler.phase, "running");
  if (ui) {
    const origin = `http://127.0.0.1:${port}`;
    const pairing = yield* exec(
      node,
      [bin, "auth", "pairing", "create", "--base-dir", baseDir, "--base-url", origin, "--json"],
      { cwd: root, env },
    ).pipe(Effect.flatMap(Schema.decodeEffect(Schema.fromJsonString(PairingLink))));
    const { environmentId } = yield* HttpClient.HttpClient.pipe(
      Effect.flatMap((http) => http.get(`${origin}/.well-known/t3/environment`)),
      Effect.flatMap((response) => response.text),
      Effect.flatMap(Schema.decodeEffect(Schema.fromJsonString(Descriptor))),
    );
    const measured = yield* measureUi({
      pairingUrl: pairing.pairUrl,
      threadUrl: `${origin}/${environmentId}/${firstThreadId}`,
      serverPid,
    });
    const result = { threads, running: runningThreads, ...measured };
    const report = yield* encodePretty({ ...result, budget: budget.ui });
    yield* Console.log(report);
    if (flags.out !== undefined) yield* fs.writeFileString(flags.out, `${report}\n`);
    const failures = uiBudgetFailures(budget.ui, result);
    for (const failure of failures) yield* Console.error(`fleet-metrics: ${failure}`);
    if (failures.length > 0) return yield* new FleetError({ message: "RAM budget exceeded" });
    return;
  }
  if (llmStatsUrl === undefined) {
    yield* Effect.sleep(Duration.seconds(Math.max(0, turnSeconds - fleet.launchSeconds - 5)));
  } else {
    // Sessions start after their launch returns, so the end of the turns comes from the LLM.
    yield* readLlmStats(llmStatsUrl).pipe(
      Effect.filterOrFail((llm) => llm.completed >= fleet.launched),
      Effect.retry({ schedule: Schedule.spaced(Duration.seconds(5)), times: turnSeconds }),
      Effect.ignore,
    );
  }
  for (const wait of fleetWaitPlan(timing)) {
    yield* Ref.set(sampler.phase, wait.phase);
    yield* Effect.sleep(Duration.seconds(wait.seconds));
  }

  const phases = Object.fromEntries(
    [...sampler.phases].map(([name, stats]) => [
      name,
      {
        peakTotalMB: stats.peakTotalMB,
        avgCpuPercent: stats.samples === 0 ? null : Math.round(stats.cpuPercentSum / stats.samples),
        peakCpuPercent: stats.peakCpuPercent,
        peakByBucketMB: stats.peakByBucketMB,
        peakProcessesByBucket: stats.peakProcessesByBucket,
        ...(llmStatsUrl === undefined ? {} : { peakActiveStreams: stats.peakActiveStreams }),
      },
    ]),
  );
  const launch = sampler.phases.get("launch") ?? emptyStats();
  const running = sampler.phases.get("running") ?? emptyStats();
  const sessionsOpen = sampler.phases.get("sessions-open") ?? emptyStats();
  const released = sampler.phases.get("released") ?? emptyStats();
  const peakTotalMB = Math.max(launch.peakTotalMB, running.peakTotalMB);
  const memoryBudgetMB = budget.baseMB + budget.perRunningThreadMB * threads;
  const avgRunningCpu = running.samples === 0 ? null : running.cpuPercentSum / running.samples;
  const report = yield* encodePretty({
    harness,
    threads,
    launchConcurrency,
    turnSeconds,
    cores,
    ...fleet,
    ...(llmStatsUrl === undefined ? {} : { llm: yield* readLlmStats(llmStatsUrl) }),
    memory: {
      sessionsOpenMB: sessionsOpen.peakTotalMB,
      afterReleaseMB: released.peakTotalMB,
    },
    phases,
    budget: {
      memoryBudgetMB,
      peakTotalMB,
      memoryOk: peakTotalMB <= memoryBudgetMB,
      cpuBudgetPercent: budget.cpuPercent,
      cpuOk: avgRunningCpu !== null && avgRunningCpu <= budget.cpuPercent,
    },
  });
  yield* Console.log(report);
  if (flags.out !== undefined) yield* fs.writeFileString(flags.out, `${report}\n`);

  const peakByBucketMB: Record<string, number> = {};
  for (const phaseStats of [launch, running]) {
    for (const [bucket, mb] of Object.entries(phaseStats.peakByBucketMB)) {
      peakByBucketMB[bucket] = Math.max(peakByBucketMB[bucket] ?? 0, mb);
    }
  }
  const failures = fleetBudgetFailures({
    memoryBudgetMB,
    peakTotalMB,
    cpuBudgetPercent: budget.cpuPercent,
    avgRunningCpuPercent: avgRunningCpu,
    peakByBucketMB,
  });
  for (const failure of failures) yield* Console.error(`fleet-metrics: ${failure}`);
  if (failures.length > 0) {
    return yield* new FleetError({
      message: `fleet budget exceeded (${failures.length} check${failures.length === 1 ? "" : "s"})`,
    });
  }
}).pipe(
  Effect.scoped,
  Effect.provide(
    Layer.mergeAll(
      NodeServices.layer,
      NodeCrypto.layer,
      NetService.layer,
      NodeHttpClient.layerUndici,
    ),
  ),
);

NodeRuntime.runMain(program);
