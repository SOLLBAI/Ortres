// Runs Node's real UsageService.readSummary on scenario.json's steps over one state directory in
// a fresh temp home; no real transcript, credential or settings file is read. From a directory
// whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json > node.ndjson
import * as NodeFS from "node:fs";
import * as NodeSqlite from "node:sqlite";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { HttpClient, HttpClientError } from "effect/http";

const src = process.env.ORTRES_SRC;
const HostProcess = await import("@ortres/shared/HostProcess");
const ServerConfig = await import(src + "config.ts");
const ServerSettings = await import(src + "serverSettings.ts");
const Sqlite = await import(src + "persistence/Sqlite.ts");
const CodexUsageHistory = await import(src + "usage/CodexUsageHistory.ts");
const ServerSecretStore = await import(src + "auth/ServerSecretStore.ts");
const BackgroundPolicy = await import(src + "background/BackgroundPolicy.ts");
const AntigravityUsage = await import(src + "provider/Drivers/AntigravityUsage.ts");
const ProviderHostLive = await import(src + "provider/ProviderHostLive.ts");
const UsageService = await import(src + "usage/UsageService.ts");
const CursorAccountReader = await import("@ortres/provider-cursor/server/CursorAccountReader");
const CursorUsageAccounts = await import("@ortres/provider-cursor/server/CursorUsageAccounts");
const { MuseUsageHome } = await import("@ortres/provider-muse/server");

const scenario = JSON.parse(NodeFS.readFileSync(process.argv[2], "utf8"));
const root = NodeFS.realpathSync(
  NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-usage-warm-")),
);
const at = (path: string) => NodePath.join(root, ...path.split("/"));
for (const [path, content] of Object.entries(scenario.files)) {
  NodeFS.mkdirSync(NodePath.dirname(at(path)), { recursive: true });
  NodeFS.writeFileSync(at(path), content as string);
}
for (const [path, statements] of Object.entries(scenario.databases ?? {})) {
  NodeFS.mkdirSync(NodePath.dirname(at(path)), { recursive: true });
  const db = new NodeSqlite.DatabaseSync(at(path));
  for (const statement of statements as string[]) db.exec(statement);
  db.close();
}
const home = at("home");
NodeFS.mkdirSync(home, { recursive: true });

const settings = structuredClone(scenario.settings);
for (const instance of Object.values(settings.providerInstances ?? {}) as any[]) {
  if (typeof instance.config?.homePath === "string")
    instance.config.homePath = at(instance.config.homePath);
}

const platform = await Effect.runPromise(HostProcess.Platform);

const layerFor = (prefix: string, ratesDocument: unknown) =>
  Layer.fresh(CursorUsageAccounts.layer).pipe(
    Layer.provide(
      Layer.succeed(CursorAccountReader.CursorAccountReader, {
        read: () => Effect.die(new Error("no Cursor account in this recording")),
      }),
    ),
    Layer.provideMerge(
      Layer.effectDiscard(
        Effect.sync(() => {
          if (ratesDocument === undefined) return;
          const stateDir = NodePath.join(at(prefix), "userdata");
          NodeFS.mkdirSync(stateDir, { recursive: true });
          NodeFS.writeFileSync(
            NodePath.join(stateDir, "usage-model-rates.json"),
            JSON.stringify({ fetchedAtMs: scenario.ratesFetchedAtMs, document: ratesDocument }),
          );
        }),
      ),
    ),
    Layer.provideMerge(AntigravityUsage.layer),
    Layer.provideMerge(MuseUsageHome.layer),
    Layer.provideMerge(ProviderHostLive.layer),
    Layer.provideMerge(CodexUsageHistory.layer.pipe(Layer.provideMerge(Sqlite.layerMemory))),
    Layer.provideMerge(Layer.mock(BackgroundPolicy.BackgroundPolicy)({})),
    Layer.provideMerge(
      Layer.mock(ServerSecretStore.ServerSecretStore)({ get: () => Effect.succeedNone }),
    ),
    Layer.provideMerge(ServerConfig.layerTest(root, at(prefix))),
    Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
    Layer.provideMerge(Layer.succeed(HostProcess.Platform, platform)),
    Layer.provideMerge(Layer.succeed(HostProcess.Hostname, "golden-hostname")),
    Layer.provideMerge(Layer.succeed(HostProcess.HomeDirectory, home)),
    Layer.provideMerge(ServerSettings.layerTest(settings)),
    Layer.provideMerge(
      Layer.succeed(
        HttpClient.HttpClient,
        HttpClient.make((request) =>
          Effect.fail(
            new HttpClientError.HttpClientError({
              reason: new HttpClientError.TransportError({ request }),
            }),
          ),
        ),
      ),
    ),
    Layer.provideMerge(
      Layer.succeed(HostProcess.Environment, {
        HOME: home,
        USERPROFILE: home,
        ORTRES_HOST_ID: "golden-host",
        GROK_HOME: NodePath.join(home, "grok"),
        PI_CODING_AGENT_DIR: NodePath.join(home, "pi"),
        OPENCODE_DATA_DIR: NodePath.join(home, "opencode"),
        ANTIGRAVITY_DATA_DIR: NodePath.join(home, "antigravity"),
        XDG_CONFIG_HOME: NodePath.join(home, "config"),
        XDG_DATA_HOME: NodePath.join(home, "data"),
        APPDATA: NodePath.join(home, "config"),
        LOCALAPPDATA: NodePath.join(home, "local"),
        PATH: "",
      }),
    ),
  );

// Paths are written relative to the temp root with `/`, and a directory's volume id (its
// `dev:ino`, which differs per machine) as `<volume>` when there is one.
const relative = (path: string) =>
  path.startsWith(root) ? "<root>" + path.slice(root.length).split("\\").join("/") : path;
const normalize = (summary: any) => ({
  ...summary,
  readAt: "<readAt>",
  scanDurationMs: "<scanDurationMs>",
  buckets: summary.buckets.map((bucket: any) => ({
    ...bucket,
    sourcePath: relative(bucket.sourcePath),
  })),
  sources: summary.sources.map((source: any) => ({
    ...source,
    fingerprint: {
      ...source.fingerprint,
      resolvedHomePath: relative(source.fingerprint.resolvedHomePath),
      volumeId: source.fingerprint.volumeId === "" ? "" : "<volume>",
    },
  })),
});

const layer = UsageService.layer.pipe(Layer.provideMerge(layerFor("state", scenario.rates)));

// One service per run of steps up to a `restart`.
const runs: any[][] = [[]];
for (const step of scenario.steps) {
  if (step.restart) runs.push([]);
  runs.at(-1)!.push(step);
}
for (const steps of runs) {
  await Effect.runPromise(
    Effect.gen(function* () {
      const service = yield* UsageService.UsageService;
      for (const step of steps) {
        for (const [path, content] of Object.entries(step.write ?? {})) {
          NodeFS.mkdirSync(NodePath.dirname(at(path)), { recursive: true });
          NodeFS.writeFileSync(at(path), content as string);
        }
        for (const [path, content] of Object.entries(step.append ?? {})) {
          NodeFS.appendFileSync(at(path), content as string);
        }
        for (const path of step.remove ?? []) NodeFS.rmSync(at(path), { recursive: true });
        const exit = yield* Effect.exit(service.readSummary(step.input));
        yield* service.awaitPersisted;
        console.log(
          JSON.stringify({
            step: step.name,
            ...(exit._tag === "Success"
              ? { summary: normalize(exit.value) }
              : { failure: String(exit.cause) }),
          }),
        );
      }
    }).pipe(Effect.provide(layer), Effect.scoped),
  );
}
NodeFS.rmSync(root, { recursive: true, force: true });
