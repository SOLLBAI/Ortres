// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what this server makes of made-up providers and probe programs, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import type { ServerProvider } from "@ortres/contracts";
import { isCommandMissingCause, spawnAndCollect } from "@ortres/provider-core/server/snapshotProbe";
import * as HostProcess from "@ortres/shared/HostProcess";
import { resolveSpawnCommand } from "@ortres/shared/shell";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Result from "effect/Result";
import * as Stream from "effect/Stream";
import * as ChildProcess from "effect/process/ChildProcess";

import * as EventLoopMonitor from "../src/observability/EventLoopMonitor.ts";
import * as OrtresdProviderRefresh from "../src/ortresd/OrtresdProviderRefresh.ts";
import * as OrtresdServerConfig from "../src/ortresd/OrtresdServerConfig.ts";
import * as ProviderInstanceRegistry from "../src/provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../src/provider/ProviderRegistry.ts";
import type { ProviderSnapshotOptions } from "../src/provider/providerSnapshotsForClient.ts";
import * as UsageLimitSources from "../src/usage/UsageLimitSources.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-provider-answers-golden.ts <output.json>");
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;

// The keys of an entry are in alphabetical order, as ortresd writes them: a digest covers the text.
const entries = {
  slashCommands: [{ description: "Review the change", name: "review" }],
  skills: [
    { description: "Ships it", enabled: true, name: "ship", path: "/skills/ship", scope: "user" },
  ],
};
const provider = (instanceId: string, more: Json = {}): Json => ({
  instanceId,
  driver: instanceId,
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-01-01T00:00:00.000Z",
  models: [],
  ...entries,
  workspaceSnapshots: [{ cwd: "/w", checkedAt: "2026-01-01T00:00:00.000Z", ...entries }],
  ...more,
});
/** `codex` can scan a folder and has models to read again, and so has `off`, which is not on. */
const providers = [provider("codex"), provider("grok"), provider("off", { enabled: false })];
const scanning = ["codex", "off"];

interface Asked {
  readonly tag: "providerRefreshPrepare" | "providerRefreshRun";
  readonly input: Json;
  /** Its models cannot be read. */
  readonly signedOut?: true;
}
const prepare = (input: Json): Asked => ({ tag: "providerRefreshPrepare", input });
const run = (input: Json, more: { readonly signedOut?: true } = {}): Asked => ({
  tag: "providerRefreshRun",
  input,
  ...more,
});
const asked: ReadonlyArray<Asked> = [
  prepare({}),
  prepare({ modelCatalogOnly: true, refreshModels: true, reloadSecrets: true }),
  prepare({ refreshModels: true }),
  prepare({ refreshModels: true, instanceId: "codex", cwd: "/w", fresh: true }),
  prepare({ refreshModels: true, reloadSecrets: true, fresh: false }),
  prepare({ reloadSecrets: true }),
  prepare({ reloadSecrets: true, instanceId: "codex" }),
  run({}),
  run({ cwd: "/w" }),
  run({ instanceId: "codex" }),
  run({ instanceId: "codex", cwd: "/w" }),
  run({ instanceId: "codex", cwd: "/w", fresh: true, reloadSecrets: true }),
  run({ reloadSecrets: true }),
  run({ reloadSecrets: true, instanceId: "grok" }),
  run({ refreshModels: true }),
  run({ refreshModels: true, instanceId: "codex" }),
  run({ refreshModels: true, instanceId: "grok" }),
  run({ refreshModels: true, instanceId: "off" }),
  run({ refreshModels: true }, { signedOut: true }),
  run({ refreshModels: true, instanceId: "grok" }, { signedOut: true }),
  run({ omitProviders: true }),
  run({ omitProviders: true, instanceId: "codex" }),
  run({ omitProviders: true, instanceId: "codex", cwd: "/w" }),
  run({ workspaceSnapshotsOnDemand: true }),
  run({ workspaceSnapshotsOnDemand: true, instanceId: "codex", cwd: "/w" }),
  run({ workspaceSnapshotsOnDemand: true, providerCatalogsOnDemand: true }),
  run({
    workspaceSnapshotsOnDemand: true,
    providerCatalogsOnDemand: true,
    instanceId: "codex",
    cwd: "/w",
  }),
];

const answer = Effect.fn("answer")(function* (question: Asked) {
  const calls: Array<unknown> = [];
  const call = (...called: ReadonlyArray<unknown>) =>
    Effect.sync(() => {
      calls.push(called);
      return providers as never;
    });
  const refreshes = (instanceId: string) => () =>
    question.signedOut
      ? Effect.fail({ detail: `${instanceId} is signed out.` })
      : call("models", instanceId).pipe(Effect.asVoid);
  const layer = Layer.mergeAll(
    OrtresdProviderRefresh.layer,
    Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
      listInstances: Effect.succeed(
        providers.map(({ instanceId }) => ({
          instanceId,
          ...(scanning.includes(instanceId as string)
            ? { snapshotForCwd: () => Effect.void, refreshModels: refreshes(instanceId as string) }
            : {}),
        })) as never,
      ),
    }),
  );
  return yield* Effect.gen(function* () {
    const refresh = yield* OrtresdProviderRefresh.OrtresdProviderRefresh;
    const handlers = yield* OrtresdProviderRefresh.makeHandlers;
    yield* refresh.register({
      registry: {
        refresh: () => call("refresh"),
        refreshInstance: (id: string) => call("refreshInstance", id),
        reloadSecretsAndRefresh: (id?: string) => call("reloadSecretsAndRefresh", id ?? null),
        refreshWorkspaceSnapshot: (input: Json) => call("refreshWorkspaceSnapshot", input),
        invalidateModelCaches: ({ instanceId, cwd, fresh }: Json) =>
          call("invalidateModelCaches", {
            instanceId: instanceId ?? null,
            cwd: cwd ?? null,
            fresh: fresh ?? null,
          }),
        refreshModelCatalog: call("refreshModelCatalog"),
      } as never,
      instances: yield* ProviderInstanceRegistry.ProviderInstanceRegistry,
      secrets: { invalidate: () => call("forgetSecrets") } as never,
      settings: Effect.fail("unreadable"),
      workspaceScanDirectory: (cwd) => Effect.succeed(`${cwd}/main`),
    });
    const answered = yield* handlers[question.tag](question.input);
    return { ...question, answer: answered, calls };
  }).pipe(Effect.provide(layer));
});

type Step = { readonly providers: ReadonlyArray<Json> } | { readonly sources: ReadonlyArray<Json> };
const source = (...drivers: ReadonlyArray<string>) => ({
  accounts: drivers.map((driver) => ({ driver })),
});
const steps: ReadonlyArray<Step> = [
  { providers: [provider("codex", { version: "1.1.0" })] },
  { sources: [source("codex")] },
  { sources: [source("codex"), source("codex")] },
  { sources: [source("grok")] },
  { providers },
  { sources: [] },
];
const options: ReadonlyArray<ProviderSnapshotOptions> = [
  [false, false, false, false],
  [true, false, false, false],
  [false, true, false, false],
  [false, true, true, false],
  [true, true, true, true],
  [false, false, true, true],
].map(([limits, snapshots, catalogs, digests]) => ({
  usageLimitsCommand: limits!,
  workspaceSnapshotsOnDemand: snapshots!,
  providerCatalogsOnDemand: catalogs!,
  providerCatalogDigests: digests!,
}));

const follow = Effect.fn("follow")(function* (asks: ProviderSnapshotOptions) {
  const changes = yield* Queue.unbounded<ReadonlyArray<ServerProvider>>();
  const sources = yield* Queue.unbounded<ReadonlyArray<never>>();
  yield* Queue.offer(sources, []);
  const layer = Layer.mergeAll(
    Layer.mock(ProviderRegistry.ProviderRegistry)({
      getProviders: Effect.succeed(providers as never),
      streamChanges: Stream.fromQueue(changes),
    }),
    Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
      listInstances: Effect.succeed(
        scanning.map((instanceId) => ({ instanceId, snapshotForCwd: () => Effect.void })) as never,
      ),
    }),
    Layer.mock(UsageLimitSources.UsageLimitSources)({ streamChanges: Stream.fromQueue(sources) }),
    Layer.mock(EventLoopMonitor.EventLoopMonitor)({
      latestNoticeableStall: Effect.undefined,
    }),
  );
  const told: Array<Json> = [];
  const settled = Effect.sleep("50 millis").pipe(
    Effect.map(() => told.splice(0).map(({ networkInterfaces: _, ...event }) => event)),
  );
  return yield* Effect.gen(function* () {
    const config = yield* OrtresdServerConfig.make;
    yield* config.feed(asks).pipe(
      Stream.runForEach((event) => Effect.sync(() => told.push(event as Json))),
      Effect.forkScoped,
    );
    const first = yield* settled;
    const later = [];
    for (const step of steps) {
      yield* "providers" in step
        ? Queue.offer(changes, step.providers as never)
        : Queue.offer(sources, step.sources as never);
      later.push(yield* settled);
    }
    return { options: asks, first, later };
  }).pipe(Effect.scoped, Effect.provide(layer));
});

const MAX_BYTES = 8 * 1024 * 1024;
interface Probe {
  readonly name: string;
  /** The program, for `/bin/sh` and for `cmd.exe`; none is there without them. */
  readonly sh?: string;
  readonly cmd?: string;
  readonly args?: ReadonlyArray<string>;
  /** The length of `big.txt` beside the program. */
  readonly big?: number;
  readonly timeoutMs?: number;
}
const wait = (seconds: number) => ({
  sh: `/bin/sleep ${seconds}`,
  cmd: `%SystemRoot%\\System32\\ping.exe -n ${seconds + 1} 127.0.0.1 >nul`,
});
const probes: ReadonlyArray<Probe> = [
  {
    name: "prints on both streams and fails",
    sh: 'echo "1.2.3 $1 $MADE_UP"; echo warned >&2; exit 3',
    cmd: "echo 1.2.3 %1 %MADE_UP%\r\necho warned>&2\r\nexit /b 3",
    args: ["--version"],
  },
  { name: "is not there", args: ["--version"] },
  {
    name: "prints as much as is read",
    sh: "/bin/cat big.txt",
    cmd: "type big.txt",
    big: MAX_BYTES,
  },
  {
    name: "prints too much",
    sh: "/bin/cat big.txt",
    cmd: "type big.txt",
    big: MAX_BYTES + 1,
  },
  {
    name: "warns too much",
    sh: "/bin/cat big.txt >&2",
    cmd: "type big.txt>&2",
    big: MAX_BYTES + 1,
  },
  {
    name: "prints and warns too much",
    sh: "/bin/cat big.txt; /bin/cat big.txt >&2",
    cmd: "type big.txt\r\ntype big.txt>&2",
    big: MAX_BYTES + 1,
  },
  {
    name: "ends in time",
    sh: "echo done > late.txt",
    cmd: "echo done> late.txt",
    timeoutMs: 20_000,
  },
  {
    name: "takes too long",
    sh: `${wait(2).sh}\necho done > late.txt`,
    cmd: `${wait(2).cmd}\r\necho done> late.txt`,
    timeoutMs: 300,
  },
];

const probe = Effect.fn("probe")(function* (entry: Probe, index: number) {
  const folder = requireGoldenPath(NodePath.join(goldenHome, `probe-${index}`));
  NodeFS.mkdirSync(folder);
  const windows = (yield* HostProcess.Platform) === "win32";
  if (entry.sh !== undefined) {
    if (windows) {
      NodeFS.writeFileSync(NodePath.join(folder, "probe.cmd"), `@echo off\r\n${entry.cmd}\r\n`);
    } else {
      NodeFS.writeFileSync(NodePath.join(folder, "probe"), `#!/bin/sh\n${entry.sh}\n`, {
        mode: 0o755,
      });
    }
  }
  if (entry.big !== undefined) {
    NodeFS.writeFileSync(NodePath.join(folder, "big.txt"), "a".repeat(entry.big));
  }
  const host = yield* HostProcess.Environment;
  // Nothing else is on this PATH, so no provider of this machine can start.
  const env: Record<string, string> = {
    PATH: folder,
    MADE_UP: "given",
    ...(windows ? { PATHEXT: ".CMD", SystemRoot: host.SystemRoot ?? "C:\\Windows" } : {}),
  };
  const command = yield* resolveSpawnCommand("probe", entry.args ?? [], { env });
  const ended = yield* spawnAndCollect(
    "probe",
    ChildProcess.make(command.command, command.args, { env, cwd: folder, shell: command.shell }),
  ).pipe(Effect.result, Effect.timeoutOption(entry.timeoutMs ?? 60_000));
  if (Option.isNone(ended)) yield* Effect.sleep("4 seconds");
  const finished = NodeFS.existsSync(NodePath.join(folder, "late.txt"));
  const lines = (text: string) => text.replaceAll("\r\n", "\n");
  const shown = Option.match(ended, {
    onNone: () => ({ timedOut: true }),
    onSome: Result.match({
      onSuccess: ({ stdout, stderr, code }): Json =>
        entry.big === undefined
          ? { stdout: lines(stdout), stderr: lines(stderr), code }
          : { stdoutLength: stdout.length, stderr: lines(stderr), code },
      onFailure: (error): Json =>
        isCommandMissingCause(error) ? { missing: true } : { failed: error.message },
    }),
  });
  return { ...entry, result: shown, finished };
});

const golden = await Effect.runPromise(
  Effect.gen(function* () {
    return {
      providers,
      scanning,
      steps,
      refreshes: yield* Effect.forEach(asked, answer),
      feeds: yield* Effect.forEach(options, follow),
      probes: yield* Effect.forEach(probes, probe),
    };
  }).pipe(Effect.provide(NodeServices.layer)),
);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(
  `Recorded ${golden.refreshes.length} answers, ${golden.feeds.length} feeds and ${golden.probes.length} probes.`,
);
