// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real settings service makes of made-up files, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  DEFAULT_SERVER_SETTINGS,
  ProviderInstanceMutation,
  ServerSettings,
  ServerSettingsPatch,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as PlatformError from "effect/PlatformError";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import * as ServerConfig from "../src/config.ts";
import * as OrtresdInference from "../src/ortresd/OrtresdInference.ts";
import * as OrtresdLocalEngines from "../src/ortresd/OrtresdLocalEngines.ts";
import * as OrtresdOrchestration from "../src/ortresd/OrtresdOrchestration.ts";
import * as OrtresdOrchestrationHost from "../src/ortresd/OrtresdOrchestrationHost.ts";
import * as OrtresdStorageCleanup from "../src/ortresd/OrtresdStorageCleanup.ts";
import * as OrtresdUsageLimits from "../src/ortresd/OrtresdUsageLimits.ts";
import * as SqlitePersistence from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as Settings from "../src/serverSettings.ts";
import * as UsageLimitSources from "../src/usage/UsageLimitSources.ts";
import * as HostProcess from "@ortres/shared/HostProcess";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-settings-golden.ts <output.json>");
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
type Step =
  | { readonly read: true }
  /** Answers of the requests ortresd sends to this server. */
  | { readonly ask: string; readonly payload?: unknown }
  | { readonly update: Json }
  | { readonly instance: Json; readonly patch?: Json }
  /** An edit from outside, then what its watcher does; `null` deletes the file. */
  | { readonly outside: string | null }
  | { readonly secret: string; readonly value: string | null }
  /** Every later write of it fails. */
  | { readonly failing: string };
interface Case {
  readonly name: string;
  readonly file?: string;
  readonly secrets?: Readonly<Record<string, string>>;
  readonly projects?: ReadonlyArray<Readonly<Record<string, string | number | null>>>;
  readonly used?: ReadonlyArray<readonly [provider: string, instance: string | null]>;
  readonly steps?: ReadonlyArray<Step>;
  /** Also what a new server makes of the home as it was before each write. */
  readonly stops?: true;
}

const file = (settings: unknown) => JSON.stringify(settings);
const encoded = (text: string) => Buffer.from(text).toString("base64url");
const environmentSecret = (instance: string, name: string) =>
  `provider-env-${encoded(instance)}-${encoded(name)}`;
const hostSecret = (kind: string, field: string, host?: string) =>
  `source-control-${encoded(kind)}-${encoded(field)}${host === undefined ? "" : `-${encoded(host)}`}`;
const REDACTED = "••••••";
const reference = { provider: "vault", reference: "op://made/up/field" };
const vault = { kind: "one_password", label: "Vault", config: { account: "made-up" } };
const later = { kind: "later_kind", label: "Later", config: { token: "made-up-hidden" } };
const variable = (name: string, value: unknown, more: Json = {}) => ({
  name,
  value,
  sensitive: true,
  ...more,
});
const codex = (environment: ReadonlyArray<unknown>, more: Json = {}) => ({
  driver: "codex",
  enabled: true,
  environment,
  config: {},
  ...more,
});
const script = {
  id: "build",
  name: "Build",
  command: "make",
  icon: "build",
  runOnWorktreeCreate: false,
};
const folded = { projectSettingsFolded: true };
const twoVariables = {
  ...folded,
  providerInstances: {
    codex: codex([
      variable("FIRST", "", { valueRedacted: true }),
      variable("SECOND", "", { valueRedacted: true }),
    ]),
  },
};
const twoSecrets = {
  [environmentSecret("codex", "FIRST")]: "one",
  [environmentSecret("codex", "SECOND")]: "two",
};
const inline = {
  sourceControlHosts: {
    bitbucket: { accessToken: "made-up-access", email: "a@example.com" },
    github: { tokens: { "GitHub.com ": "made-up-token", "ghe.example": REDACTED } },
  },
  cloudSpeechCredentials: { openai: "made-up-speech" },
  usageLimitSources: {
    hub: { kind: "cliproxy", url: "http://hub.example", managementKey: "made-up-key" },
    page: { kind: "http", url: "http://page.example" },
  },
  inferenceServers: {
    lab: { baseUrl: "http://lab.example/v1", apiKey: "made-up-lab" },
  },
  textGenerators: {
    writer: { kind: "openaiCompatible", baseUrl: "http://writer.example/v1", apiKey: reference },
  },
  providerInstances: { codex: codex([variable("TOKEN", "made-up-inline")]) },
  secretProviders: { vault, later },
};

const read: Step = { read: true };
const broken: ReadonlyArray<readonly [string, string]> = [
  ["empty", ""],
  ["not JSON", "{ not json"],
  ["an array", "[]"],
  ["null", "null"],
  ["a mark at the start", `\u{feff}${file({ showReasoning: true })}`],
  ["a wrong type", file({ ...folded, defaultAutoPull: "yes" })],
  ["a wrong legacy field", file({ ...folded, providers: "codex" })],
  [
    "a wrong type beside legacy providers",
    file({ defaultAutoPull: "yes", providers: { codex: { enabled: true } } }),
  ],
  ["a legacy list", file({ ...folded, bitbucket: [] })],
  ["a wrong instance id", file({ providerInstances: { "1x": { driver: "codex" } } })],
];

const cases: ReadonlyArray<Case> = [
  { name: "no file", steps: [read, { update: { defaultAutoPull: true } }] },
  ...broken.map(([what, text]): Case => ({
    name: `broken: ${what}`,
    file: text,
    projects: [{ project_id: "p1", auto_pull: 1 }],
    steps: [
      { update: { defaultAutoPull: true } },
      { instance: { operation: "remove", instanceId: "codex" } },
      { outside: file({ branchNamePrefix: "fixed" }) },
      { update: { defaultAutoPull: true } },
    ],
  })),
  {
    name: "comments and trailing commas",
    file: `{\n  // a note\n  "defaultAutoPull": true, /* more */\n  "branchNamePrefix": " team ",\n}\n`,
    steps: [{ update: { ghqCloneLayout: true } }],
  },
  {
    name: "unknown keys go with the next write",
    file: file({ ...folded, fromLater: { a: 1 }, defaultAutoPull: true }),
    steps: [{ update: { ghqCloneLayout: true } }],
  },
  {
    name: "retired values",
    file: file({
      ...folded,
      responseStreamingMode: "token",
      compactIdleThreads: "off",
      environmentIcon: "unheard-of",
      projectSettingsOverrides: { p1: { responseStreamingMode: "token", later: 1 } },
    }),
    steps: [{ update: { idleCompaction: "beforeCacheExpires" } }],
  },
  {
    name: "a stored text generation choice",
    file: file({
      ...folded,
      textGenerationModelSelection: { instanceId: "claudeAgent", model: "made-up" },
      providerInstances: { claudeAgent: { driver: "claudeAgent", enabled: true } },
    }),
    steps: [{ update: { textGenerationModelSelection: { model: "other" } } }],
  },
  ...(["any", "local", "none"] as const).map((textGenerationFallback): Case => ({
    name: `text generation falls back to ${textGenerationFallback}`,
    file: file({
      ...folded,
      textGenerationFallback,
      defaultModelSelection: { instanceId: "home", model: "mine" },
      inferenceServers: { lab: { baseUrl: "http://lab.example/v1" } },
      providerInstances: {
        claudeAgent: { driver: "claudeAgent", enabled: true },
        home: {
          driver: "opencode",
          enabled: true,
          inferenceServerId: "lab",
          config: { customModels: ["mine"] },
        },
      },
    }),
    steps: [{ update: { inferenceServers: { lab: null } } }],
  })),
  {
    name: "enabled flags inside the config",
    file: file({
      ...folded,
      providerInstances: {
        codex: { driver: "codex", enabled: true, config: { enabled: false, homePath: "/x" } },
        claudeAgent: { driver: "claudeAgent", config: { enabled: true } },
        cursor: { driver: "cursor", config: { enabled: "yes" } },
        later: { driver: "later", config: [1] },
      },
    }),
    steps: [{ update: { defaultAutoPull: true } }],
  },
  {
    name: "legacy providers",
    file: file({
      ...folded,
      providers: {
        codex: { enabled: false, homePath: "/x" },
        claudeAgent: { enabled: true },
        cursor: {},
        grok: { enabled: false },
        opencode: { serverPassword: "made-up", serverUrl: "http://x" },
        pi: { enabled: true },
        fx: [],
        "1x": { enabled: true },
        kiro: null,
      },
      providerInstances: { mine: { driver: "grok" }, other: { driver: "grok" } },
    }),
    used: [
      ["cursor", null],
      ["grok", "mine"],
      ["codex", "codex"],
    ],
    stops: true,
  },
  {
    name: "legacy providers that keep nothing",
    file: file({ ...folded, providers: {} }),
    used: [["cursor", "cursor"]],
  },
  { name: "history without legacy providers", file: file(folded), used: [["cursor", "cursor"]] },
  {
    name: "projects of the database",
    projects: [
      {
        project_id: "p1",
        auto_pull: 1,
        default_thread_env_mode: "worktree",
        default_model_selection_json: file({ provider: "codex", model: "made-up" }),
        scripts_json: file([script]),
      },
      {
        project_id: "p2",
        default_thread_env_mode: "elsewhere",
        default_model_selection_json: "null",
        scripts_json: "[]",
      },
      { project_id: "p3", default_model_selection_json: "{", scripts_json: file([{ id: 1 }]) },
      { project_id: "p4", auto_pull: 1, deleted_at: "2026-01-01T00:00:00.000Z" },
    ],
    steps: [{ update: { projectSettingsOverrides: { p1: null } } }],
    stops: true,
  },
  {
    name: "projects of older settings",
    file: file({
      projectAgentBrowserAccessOverrides: { p1: true },
      projectAutoPullOverrides: { p1: false, p2: true },
      projectScriptOverrides: { p1: null, p2: [script] },
      projectSettingsOverrides: { p2: { defaultAutoPull: false }, p3: {} },
    }),
    projects: [
      { project_id: "p1", auto_pull: 1, scripts_json: file([script]) },
      { project_id: "p2", auto_pull: 1, scripts_json: file([script, script]) },
    ],
  },
  {
    name: "projects already folded",
    file: file(folded),
    projects: [{ project_id: "p1", auto_pull: 1 }],
  },
  {
    name: "legacy source control",
    file: file({
      ...folded,
      bitbucket: { accessToken: REDACTED, apiToken: REDACTED, email: "a@example.com" },
      github: { tokens: { "github.com": REDACTED, "ghe.example": "made-up-inline" } },
    }),
    secrets: {
      "bitbucket-access-token": "old-access",
      [`github-token-${encoded("github.com")}`]: "old-token",
    },
    stops: true,
  },
  {
    name: "legacy source control beside the newer",
    file: file({
      ...folded,
      sourceControlHosts: { bitbucket: { email: "new@example.com" } },
      bitbucket: { accessToken: REDACTED },
    }),
    secrets: { "bitbucket-access-token": "old-access" },
  },
  {
    name: "legacy source control whose secret cannot be copied",
    file: file(folded),
    secrets: { "bitbucket-access-token": "old-access" },
    steps: [
      { failing: hostSecret("bitbucket", "accessToken") },
      { outside: file({ ...folded, bitbucket: { accessToken: REDACTED } }) },
      { update: { defaultAutoPull: true } },
    ],
  },
  { name: "secrets in the file", file: file({ ...folded, ...inline }), steps: [read], stops: true },
  {
    name: "secrets in the file and projects to fold",
    file: file(inline),
    projects: [{ project_id: "p1", auto_pull: 1 }],
  },
  {
    name: "a secret of the file that cannot be stored",
    file: file({ ...folded, sourceControlHosts: inline.sourceControlHosts }),
    steps: [
      { failing: hostSecret("bitbucket", "accessToken") },
      { outside: file({ ...folded, sourceControlHosts: inline.sourceControlHosts }) },
    ],
  },
  {
    name: "saving secrets",
    file: file(folded),
    steps: [
      {
        instance: {
          operation: "create",
          instanceId: "codex",
          instance: codex([
            variable("TOKEN", "made-up-1"),
            variable("PLAIN", "seen", { sensitive: false }),
            variable("EMPTY", ""),
            variable("NAMED", "", { secret: reference }),
          ]),
        },
        patch: { secretProviders: { vault } },
      },
      read,
      {
        instance: {
          operation: "upsert",
          instanceId: "codex",
          instance: codex([variable("TOKEN", "", { valueRedacted: true })]),
        },
      },
      { secret: environmentSecret("codex", "TOKEN"), value: "changed outside" },
      read,
      { outside: file({ ...folded, providerInstances: { codex: codex([]) } }) },
      { instance: { operation: "remove", instanceId: "codex" } },
    ],
  },
  {
    name: "a marker that echoes a reference",
    file: file({
      ...folded,
      secretProviders: { vault },
      inferenceServers: { lab: { baseUrl: "http://lab.example/v1", apiKey: reference } },
    }),
    steps: [
      {
        update: {
          inferenceServers: { lab: { baseUrl: "http://new.example/v1", apiKey: REDACTED } },
        },
      },
      { update: { secretProviders: { vault: null } } },
    ],
  },
  {
    name: "replacing and removing secrets",
    file: file(twoVariables),
    secrets: twoSecrets,
    steps: [
      {
        update: {
          providerInstances: {
            codex: codex([variable("FIRST", "new"), variable("THIRD", "three")]),
          },
        },
      },
    ],
    stops: true,
  },
  ...[
    environmentSecret("codex", "FIRST"),
    environmentSecret("codex", "THIRD"),
    environmentSecret("codex", "SECOND"),
    "settings.json",
  ].map((failing): Case => ({
    name: `a write that fails: ${failing}`,
    file: file(twoVariables),
    secrets: twoSecrets,
    steps: [
      { failing },
      {
        update: {
          providerInstances: {
            codex: codex([variable("FIRST", "new"), variable("THIRD", "three")]),
          },
        },
      },
      read,
    ],
  })),
  {
    name: "provider instances that are refused",
    file: file({ ...folded, providerInstances: { codex: codex([]) } }),
    steps: [
      { instance: { operation: "create", instanceId: "codex", instance: codex([]) } },
      { update: { secretProviders: { later } } },
      { update: { secretProviders: { vault: { ...vault, config: { account: "-" } } } } },
      { update: { secretProviders: { vault, later: null } } },
    ],
  },
  {
    name: "many settings at once",
    file: file(folded),
    steps: [
      {
        update: {
          backgroundActivity: { profile: "performance" },
          automaticGitFetchInterval: 1234.5,
          defaultModelSelection: { instanceId: "codex", model: "made-up" },
          usagePriceOverrides: {
            b: { inputCostPerMillionTokens: 1e21, outputCostPerMillionTokens: 0.0000001 },
            "10": { inputCostPerMillionTokens: 1, outputCostPerMillionTokens: 2.5 },
            "9": { inputCostPerMillionTokens: 0, outputCostPerMillionTokens: 0 },
          },
          projectSettingsOverrides: { p1: { defaultAutoPull: true } },
          setModelFavorites: [{ provider: "codex", model: "m", favorite: true }],
          recordModelUsage: { provider: "codex", model: "m", lastUsedAt: 5 },
          defaultTheme: "made-up",
          hiddenThreadTags: ["a"],
        },
      },
      { update: { projectAutoPullOverrides: { p1: null }, resetModelUsage: true } },
      { update: {} },
    ],
  },
  {
    name: "edits from outside",
    file: file(folded),
    steps: [
      { outside: file({ defaultAutoPull: true }) },
      { outside: "{" },
      { update: { ghqCloneLayout: true } },
      { outside: null },
      { update: { ghqCloneLayout: true } },
    ],
  },
  {
    name: "requests",
    file: file({
      ...folded,
      ...inline,
      backgroundActivity: { profile: "battery-saver" },
      linkedEnvironmentsEnabled: true,
      worktreesDirectory: "/made-up",
      projectSettingsOverrides: {
        p1: { worktreeCleanup: { mode: "off" }, defaultAutoPull: true },
        p2: { defaultAutoPull: true },
      },
    }),
    steps: [
      { ask: "orchestrationSettings" },
      { ask: "inferenceSettings" },
      { ask: "usageLimitSettings" },
      { ask: "storageCleanupSettings" },
      { ask: "localEngineSettings", payload: { op: "get" } },
      { ask: "localEngineSettings", payload: { op: "enable", id: "nobody" } },
      { ask: "localEngineSettings", payload: { op: "enable" } },
      {
        ask: "localEngineSettings",
        payload: { op: "add", id: "again", server: { baseUrl: "http://lab.example/v1//" } },
      },
      {
        ask: "localEngineSettings",
        payload: {
          op: "add",
          id: "engine",
          server: { baseUrl: "http://127.0.0.1:1234/v1", enabled: false, later: 1 },
        },
      },
      { ask: "localEngineSettings", payload: { op: "enable", id: "engine" } },
      {
        ask: "orchestrationUpdateSettings",
        payload: { projectSettingsOverrides: { p1: null }, later: 1 },
      },
      { ask: "orchestrationUpdateSettings", payload: { defaultAutoPull: "yes" } },
      { ask: "orchestrationSettings" },
    ],
  },
  {
    name: "requests over a broken file",
    file: "{",
    steps: [
      { ask: "orchestrationSettings" },
      { ask: "localEngineSettings", payload: { op: "get" } },
      { ask: "orchestrationUpdateSettings", payload: { defaultAutoPull: true } },
    ],
  },
];

const encode = Schema.encodeSync(ServerSettings);
const decodePatch = Schema.decodeUnknownSync(ServerSettingsPatch);
const decodeMutation = Schema.decodeUnknownSync(ProviderInstanceMutation);
const defaults: Json = encode(DEFAULT_SERVER_SETTINGS);

/** Only what differs from the defaults, so that the file stays readable. */
const changed = (settings: Json): Json => ({
  ...Object.fromEntries(
    Object.entries(settings).filter(
      ([key, value]) => JSON.stringify(value) !== JSON.stringify(defaults[key]),
    ),
  ),
  ...Object.fromEntries(
    Object.keys(defaults)
      .filter((key) => !(key in settings))
      .map((key) => [key, "<missing>"]),
  ),
});

interface Home {
  readonly file: string | null;
  readonly secrets: Record<string, string>;
}
const paths = (base: string) => ({
  settings: NodePath.join(base, "userdata", "settings.json"),
  secrets: NodePath.join(base, "userdata", "secrets"),
});
const readHome = (base: string): Home => {
  const { settings, secrets } = paths(base);
  const names = NodeFS.existsSync(secrets) ? NodeFS.readdirSync(secrets).sort() : [];
  return {
    file: NodeFS.existsSync(settings) ? NodeFS.readFileSync(settings, "utf8") : null,
    secrets: Object.fromEntries(
      names.map((name) => [
        name.replace(/\.bin$/, ""),
        NodeFS.readFileSync(NodePath.join(secrets, name), "utf8"),
      ]),
    ),
  };
};
const writeHome = (base: string, home: Home) => {
  const { settings, secrets } = paths(base);
  NodeFS.mkdirSync(secrets, { recursive: true });
  if (home.file !== null) NodeFS.writeFileSync(settings, home.file);
  for (const [name, value] of Object.entries(home.secrets)) {
    NodeFS.writeFileSync(NodePath.join(secrets, `${name}.bin`), value);
  }
};

const failure = (cause: Cause.Cause<unknown>) => {
  const error = Cause.squash(cause) as Json;
  if (error._tag !== "ServerSettingsError") throw error;
  const { operation, providerInstanceId, environmentVariable } = error;
  return { operation, providerInstanceId, environmentVariable };
};

const layerSql = SqlitePersistence.layerMemory.pipe(
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);

let folders = 0;
interface Stop extends Home {
  readonly before: string;
}

/** Runs `steps` over `home` with the real service, on a database that `fill` has set up. */
const run = Effect.fn("run")(function* (home: Home, steps: ReadonlyArray<Step>) {
  const base = requireGoldenPath(NodePath.join(goldenHome, `case-${folders++}`));
  writeHome(base, home);
  const { settings: settingsPath } = paths(base);
  const stops: Stop[] = [];
  let failing: string | undefined;
  const sql = yield* SqlClient.SqlClient;
  const fs = yield* FileSystem.FileSystem;
  const about = (name: string) =>
    Effect.suspend(() => {
      if (failing === name) return Effect.fail(name);
      stops.push({ before: name, ...readHome(base) });
      return Effect.void;
    });
  const refused = PlatformError.systemError({
    _tag: "PermissionDenied",
    module: "FileSystem",
    method: "rename",
    description: "made-up",
  });
  const files = FileSystem.FileSystem.of({
    ...fs,
    rename: Effect.fn("rename")(function* (from: string, to: string) {
      if (NodePath.resolve(to) === settingsPath) {
        yield* about("settings.json").pipe(Effect.mapError(() => refused));
      }
      yield* fs.rename(from, to);
    }),
  });
  const layerStore = Layer.effect(
    ServerSecretStore.ServerSecretStore,
    Effect.gen(function* () {
      const store = yield* ServerSecretStore.ServerSecretStore;
      const guard = (name: string) =>
        about(name).pipe(
          Effect.mapError(
            () =>
              new ServerSecretStore.SecretStorePersistError({
                resource: `secret ${name}`,
                cause: refused,
              }),
          ),
        );
      return ServerSecretStore.ServerSecretStore.of({
        ...store,
        set: Effect.fn("set")(function* (name: string, value: Uint8Array) {
          yield* guard(name);
          yield* store.set(name, value);
        }),
        remove: Effect.fn("remove")(function* (name: string) {
          // A removal that fails reports the same way to the settings.
          yield* guard(name) as ReturnType<typeof store.remove>;
          yield* store.remove(name);
        }),
      });
    }),
  ).pipe(Layer.provide(ServerSecretStore.layer));
  const layer = Settings.layer.pipe(
    Layer.provideMerge(layerStore),
    Layer.provide(ManagedPolicy.layerTest()),
    Layer.provideMerge(Layer.succeed(SqlClient.SqlClient, sql)),
    Layer.provideMerge(Layer.succeed(FileSystem.FileSystem, files)),
    Layer.provideMerge(ServerConfig.layerTest(process.cwd(), base)),
    Layer.fresh,
  );
  return yield* Effect.scoped(
    Effect.gen(function* () {
      const service = yield* Settings.ServerSettingsService;
      const { settingsPath: resolved } = yield* ServerConfig.ServerConfig;
      if (NodePath.resolve(resolved) !== settingsPath) throw new Error(`Not ${resolved}`);
      const cleanup = OrtresdStorageCleanup.make(yield* Effect.succeedNone);
      yield* cleanup.register({
        settings: service.getSettings,
        paths: Effect.succeed({}),
        isLive: () => Effect.succeed(false),
        pullRequest: () => Effect.succeed(null),
        reconcileBranch: () => Effect.void,
        threadRecords: Effect.void,
      });
      const handlers: Record<string, (payload: unknown) => Effect.Effect<unknown, Error>> = {
        ...(yield* OrtresdOrchestration.makeHandlers),
        ...(yield* OrtresdOrchestrationHost.makeHandlers.pipe(
          Effect.provideService(UsageLimitSources.UsageLimitSources, {} as never),
        )),
        ...(yield* OrtresdInference.makeHandlers),
        ...(yield* OrtresdUsageLimits.makeHandlers),
        ...(yield* OrtresdLocalEngines.makeHandlers.pipe(
          Effect.provideService(HostProcess.Environment, { PATH: "/made-up", OTHER: "no" }),
        )),
        ...(yield* OrtresdStorageCleanup.makeHandlers.pipe(
          Effect.provideService(OrtresdStorageCleanup.OrtresdStorageCleanup, cleanup),
        )),
      };
      let changes: ServerSettings[] = [];
      const answer = (exit: Exit.Exit<ServerSettings, unknown>) =>
        Exit.isSuccess(exit)
          ? { settings: changed(encode(exit.value)) }
          : { error: failure(exit.cause) };
      const results: Json[] = [answer(yield* Effect.exit(service.getSettings))];
      yield* (yield* service.subscribeChanges).pipe(
        Stream.runForEach((settings) =>
          Effect.sync(() => {
            changes.push(settings);
          }),
        ),
        Effect.forkScoped,
      );
      results[0]!.home = readHome(base);
      for (const step of steps) {
        changes = [];
        let result: Json = {};
        if ("read" in step) {
          const exit = yield* Effect.exit(service.getSettings);
          result = answer(exit);
          if (Exit.isSuccess(exit)) {
            const seen = (secretReferences: boolean) =>
              changed(
                encode(
                  Settings.redactServerSettingsForClient(exit.value, {
                    secretReferences,
                    httpUsageLimitSources: secretReferences,
                  }),
                ),
              );
            result.clients = { old: seen(false), new: seen(true) };
          }
        } else if ("ask" in step) {
          const exit = yield* Effect.exit(handlers[step.ask]!(step.payload ?? {}));
          const value = Exit.isSuccess(exit) ? (exit.value ?? null) : null;
          result = Exit.isFailure(exit)
            ? { died: true }
            : {
                answer: step.ask.startsWith("orchestration") ? changed(value as Json) : value,
              };
        } else if ("update" in step) {
          result = answer(yield* Effect.exit(service.updateSettings(decodePatch(step.update))));
        } else if ("instance" in step) {
          const mutation = decodeMutation(step.instance);
          const patch = decodePatch(step.patch ?? {});
          result = answer(yield* Effect.exit(service.updateProviderInstance(mutation, patch)));
        } else if ("outside" in step) {
          yield* service.withExternalWrite(
            Effect.sync(() => {
              if (step.outside === null) NodeFS.rmSync(settingsPath, { force: true });
              else NodeFS.writeFileSync(settingsPath, step.outside);
            }),
          );
          result = answer(yield* Effect.exit(service.getSettings));
        } else if ("secret" in step) {
          const path = NodePath.join(paths(base).secrets, `${step.secret}.bin`);
          if (step.value === null) NodeFS.rmSync(path);
          else NodeFS.writeFileSync(path, step.value);
        } else {
          failing = step.failing;
        }
        yield* Effect.sleep("20 millis");
        const told = changes.map((settings) => changed(encode(settings)));
        results.push({ ...result, told, home: readHome(base) });
      }
      return { results, stops };
    }).pipe(Effect.provide(layer)),
  );
});

const record = Effect.fn("record")(function* (entry: Case) {
  const sql = yield* SqlClient.SqlClient;
  yield* sql`DELETE FROM projection_projects`;
  yield* sql`DELETE FROM projection_thread_sessions`;
  for (const project of entry.projects ?? []) {
    const row = {
      title: "made-up",
      workspace_root: "/made-up",
      scripts_json: "[]",
      created_at: "2026-01-01T00:00:00.000Z",
      updated_at: "2026-01-01T00:00:00.000Z",
      ...project,
    };
    yield* sql`INSERT INTO projection_projects ${sql.insert(row)}`;
  }
  for (const [index, [provider, instance]] of (entry.used ?? []).entries()) {
    yield* sql`INSERT INTO projection_thread_sessions ${sql.insert({
      thread_id: `t${index}`,
      status: "ready",
      provider_name: provider,
      provider_instance_id: instance,
      updated_at: "2026-01-01T00:00:00.000Z",
    })}`;
  }
  const home = { file: entry.file ?? null, secrets: { ...entry.secrets } };
  const { results, stops } = yield* run(home, entry.steps ?? []);
  const restarted = [];
  if (entry.stops) {
    for (const { before, ...left } of stops) {
      const again = yield* run(left, []);
      restarted.push({ before, left, next: again.results[0] });
    }
  }
  return {
    ...entry,
    writes: stops.map(({ before }) => before),
    results,
    ...(entry.stops ? { restarted } : {}),
  };
});

const golden = await Effect.runPromise(
  Effect.forEach(cases, record).pipe(Effect.provide(layerSql)),
);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(`Recorded ${golden.length} cases.`);
