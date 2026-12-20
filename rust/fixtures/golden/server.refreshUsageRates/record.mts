// Runs Node's real UsageService.refreshRates on the `usage-model-rates.json` contents of
// scenario.json, each case on its own fresh service with its state directory otherwise
// empty. A case with `ratesFileAfter` rewrites the file and asks the same service again.
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json > node.ndjson
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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

const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const root = mkdtempSync(join(tmpdir(), "ortres-refresh-rates-"));
const at = (path: string) => join(root, ...path.split("/"));
const home = at("home");
mkdirSync(home, { recursive: true });

const layerFor = (prefix: string) =>
  Layer.fresh(CursorUsageAccounts.layer).pipe(
    Layer.provide(
      Layer.succeed(CursorAccountReader.CursorAccountReader, {
        read: () => Effect.die(new Error("no Cursor account in this recording")),
      }),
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
    Layer.provideMerge(Layer.succeed(HostProcess.Platform, process.platform)),
    Layer.provideMerge(Layer.succeed(HostProcess.Hostname, "golden-hostname")),
    Layer.provideMerge(Layer.succeed(HostProcess.HomeDirectory, home)),
    Layer.provideMerge(ServerSettings.layerTest({ providerInstances: {} })),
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
        GROK_HOME: join(home, "grok"),
        PI_CODING_AGENT_DIR: join(home, "pi"),
        OPENCODE_DATA_DIR: join(home, "opencode"),
        ANTIGRAVITY_DATA_DIR: join(home, "antigravity"),
        XDG_CONFIG_HOME: join(home, "config"),
        XDG_DATA_HOME: join(home, "data"),
        APPDATA: join(home, "config"),
        LOCALAPPDATA: join(home, "local"),
        PATH: "",
      }),
    ),
  );

const writeRates = (prefix: string, content: string | null) => {
  if (content === null) return;
  const stateDir = join(at(prefix), "userdata");
  mkdirSync(stateDir, { recursive: true });
  writeFileSync(join(stateDir, "usage-model-rates.json"), content);
};

// The service logs its database migrations to stdout; the recording is the `{"name"` lines.
for (const [index, testCase] of scenario.cases.entries()) {
  const prefix = `state-${index}`;
  writeRates(prefix, testCase.ratesFile);
  const exit = await Effect.runPromiseExit(
    Effect.gen(function* () {
      const service = yield* UsageService.UsageService;
      const pricing = yield* service.refreshRates;
      const pricingAfter =
        testCase.ratesFileAfter === undefined
          ? undefined
          : yield* Effect.sync(() => writeRates(prefix, testCase.ratesFileAfter)).pipe(
              Effect.andThen(service.refreshRates),
            );
      return { pricing, pricingAfter };
    }).pipe(
      Effect.provide(UsageService.layer.pipe(Layer.provideMerge(layerFor(prefix)))),
      Effect.scoped,
    ),
  );
  console.log(
    JSON.stringify({
      name: testCase.name,
      ...(exit._tag === "Success"
        ? {
            pricing: exit.value.pricing,
            ...(exit.value.pricingAfter === undefined
              ? {}
              : { pricingAfter: exit.value.pricingAfter }),
          }
        : { failure: String(exit.cause) }),
    }),
  );
}
rmSync(root, { recursive: true, force: true });
