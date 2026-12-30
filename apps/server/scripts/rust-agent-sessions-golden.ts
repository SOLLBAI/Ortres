// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real scanner answers, for the Rust port.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeZlib from "node:zlib";

import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  AgentSessionImportSource,
  ServerSettings as ServerSettingsSchema,
  type OrchestrationProjectShell,
} from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { TestClock } from "effect/testing";

import * as ServerConfig from "../src/config.ts";
import * as ProjectStore from "../src/orchestration-v2/ProjectStore.ts";
import * as ProviderSessionRuntime from "../src/persistence/ProviderSessionRuntime.ts";
import * as AgentSessionScanner from "../src/project/AgentSessionScanner.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [fixture] = process.argv.slice(2);
if (fixture === undefined) throw new Error("Name the fixture folder.");
const cases = JSON.parse(NodeFS.readFileSync(NodePath.join(fixture, "cases.json"), "utf8"));
const root = NodeFS.realpathSync.native(
  NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "agent-sessions-golden-")),
);
const home = NodePath.join(root, "home");
// Codex and Pi homes come from the process's own home, which must never be the real one.
for (const name of Object.keys(process.env)) {
  if (/^(?:HOME|USERPROFILE|CODEX_HOME|CLAUDE_CONFIG_DIR|PI_CODING_AGENT_.*)$/i.test(name)) {
    delete process.env[name];
  }
}
process.env.HOME = home;
process.env.USERPROFILE = home;
if (NodeOS.homedir() !== home) throw new Error("The home folder is not the throwaway one.");

const encodeRecord = (record: unknown) =>
  typeof record === "string" ? record : JSON.stringify(record);

for (const file of cases.files) {
  const target = NodePath.join(root, file.path);
  NodeFS.mkdirSync(NodePath.dirname(target), { recursive: true });
  let contents: string = file.text ?? "";
  for (let n = 0; n < (file.repeat ?? 1); n++) {
    for (const record of file.records ?? []) {
      contents += `${encodeRecord(record).replaceAll("{n}", String(n))}\n`;
    }
  }
  NodeFS.writeFileSync(
    target,
    target.endsWith(".zst") ? NodeZlib.zstdCompressSync(contents) : contents,
  );
  NodeFS.utimesSync(target, file.mtimeMs / 1000, file.mtimeMs / 1000);
}
const state = new NodeSqlite.DatabaseSync(NodePath.join(home, ".codex", "state_5.sqlite"));
for (const statement of cases.codexState) state.exec(statement);
state.close();

const projects = cases.projects.map(
  (project: { id: string; workspaceRoot: string }) =>
    ({
      ...project,
      title: "Project",
      defaultModelSelection: null,
      scripts: [],
      createdAt: "2026-01-01T00:00:00.000Z",
      updatedAt: "2026-01-01T00:00:00.000Z",
    }) as unknown as OrchestrationProjectShell,
);
const { providerInstances } = Schema.decodeSync(ServerSettingsSchema)({
  providerInstances: cases.providerInstances,
});
const layer = AgentSessionScanner.layer.pipe(
  Layer.provide(
    Layer.mergeAll(
      ServerSettings.layerTest({ enableAgentHistoryImport: true, providerInstances }),
      ServerConfig.layerTest(home, NodePath.join(home, ".ortres")),
      Layer.mock(ProjectStore.ProjectStoreV2)({ listShells: () => Effect.succeed(projects) }),
      Layer.mock(ProviderSessionRuntime.ProviderSessionRuntimeRepository)({
        list: () => Effect.succeed([]),
      }),
    ),
  ),
  Layer.provideMerge(NodeServices.layer),
  Layer.provide(Layer.succeed(HostProcess.HomeDirectory, home)),
);

/** Leaves out what differs between two copies of the same files. */
const redact = (value: unknown): unknown =>
  JSON.parse(
    JSON.stringify(value, (key, inner) =>
      key === "device" || key === "inode" || key === "birthtimeMs"
        ? undefined
        : typeof inner === "string"
          ? inner.replaceAll(root, "<root>").replaceAll("\\", "/")
          : inner !== null && typeof inner === "object" && String(inner.filePath).endsWith(".zst")
            ? { ...inner, size: 0 }
            : inner,
    ),
  );

const recorded = await Effect.runPromise(
  Effect.gen(function* () {
    yield* TestClock.setTime(cases.nowMs);
    const scanner = yield* AgentSessionScanner.AgentSessionScanner;
    const lines: Array<unknown> = [{ name: "scan", answer: redact(yield* scanner.scan) }];
    for (const workspaceRoot of cases.roots) {
      const first = yield* Stream.runCollect(scanner.recentThreads(workspaceRoot));
      const outcomes = Array.from(first);
      lines.push({ name: "recent", workspaceRoot, outcomes: redact(outcomes) });
      const completed: ReadonlyArray<AgentSessionImportSource> = outcomes.flatMap((outcome) =>
        outcome._tag === "Importable" ? [outcome.source] : [],
      );
      const again = yield* Stream.runCollect(scanner.recentThreads(workspaceRoot, completed));
      lines.push({ name: "again", workspaceRoot, outcomes: redact(Array.from(again)) });
    }
    return lines;
  }).pipe(Effect.provide(layer.pipe(Layer.provideMerge(TestClock.layer())))),
);
const output = recorded.map((line) => `${JSON.stringify(line)}\n`).join("");
NodeFS.rmSync(root, { recursive: true, force: true });
if (/"(?:path|filePath)":"(?!<root>|~)/.test(output)) {
  throw new Error("The scan left the throwaway folder; nothing was recorded.");
}
NodeFS.writeFileSync(NodePath.join(fixture, "node.ndjson"), output);
