// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real services answer ortresd about pull requests, the GitHub app and terminals, over made-up hosts, for ortresd without Node.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  DEFAULT_SERVER_SETTINGS,
  type OrchestrationProjectShell,
  type ServerSettings as Settings,
  TerminalError,
} from "@ortres/contracts";
import * as FeatureFlags from "@ortres/shared/FeatureFlags";
import * as HostProcess from "@ortres/shared/HostProcess";
import { applyServerSettingsPatch } from "@ortres/shared/serverSettings";
import * as SourceControlHost from "@ortres/source-control-core/server/SourceControlHost";
import type { SourceControlProvider } from "@ortres/source-control-core/server/SourceControlProvider";
import * as SourceControlRateLimit from "@ortres/source-control-core/server/SourceControlRateLimit";
import { driver } from "@ortres/source-control-github/server/driver";
import { fakePullRequestProvider } from "@ortres/source-control-testing/fakeSourceControlDriver";
import * as TestSourceControlHost from "@ortres/source-control-testing/TestSourceControlHost";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { HttpClient, HttpClientResponse } from "effect/http";
import * as KeyValueStore from "effect/persistence/KeyValueStore";

import * as OrtresdGitHubAppTokens from "../src/ortresd/OrtresdGitHubAppTokens.ts";
import * as OrtresdInternal from "../src/ortresd/OrtresdInternal.ts";
import * as OrtresdPullRequests from "../src/ortresd/OrtresdPullRequests.ts";
import * as PullRequestFilesViewed from "../src/persistence/PullRequestFilesViewed.ts";
import * as SqlitePersistence from "../src/persistence/Sqlite.ts";
import * as ProjectService from "../src/project/ProjectService.ts";
import * as RepositoryIdentityResolver from "../src/project/RepositoryIdentityResolver.ts";
import { deriveProviderInstanceConfigMap } from "../src/provider/ProviderInstanceRegistryHydration.ts";
import * as PullRequestProviderRegistry from "../src/pullRequest/PullRequestProviderRegistry.ts";
import * as PullRequestReadCache from "../src/pullRequest/PullRequestReadCache.ts";
import * as PullRequestService from "../src/pullRequest/PullRequestService.ts";
import * as ServerSettings from "../src/serverSettings.ts";
import * as SourceControlBuiltInDrivers from "../src/sourceControl/builtInDrivers.ts";
import * as SourceControlProviderRegistry from "../src/sourceControl/SourceControlProviderRegistry.ts";
import { resolveProviderInstanceTerminalEnvironment } from "../src/terminal/Manager.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-forge-without-node-golden.ts <output.json>");
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
interface Step {
  readonly ask: string;
  readonly payload: Json;
}
const ask = (tag: string, payload: Json): Step => ({ ask: tag, payload });
type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown, Error>>>;
const encoded = (value: unknown) => JSON.stringify(value);
const decoded = (text: string) => JSON.parse(text) as Json;

const answerOf = (exit: Exit.Exit<unknown, unknown>) => {
  if (Exit.isSuccess(exit)) return { answer: exit.value ?? null };
  const error = Cause.squash(exit.cause);
  return { died: error instanceof Error ? error.message : String(error) };
};

const project = (id: string, repository: string) =>
  ({
    id,
    title: id,
    workspaceRoot: `/work/${id}`,
    repositoryIdentity: {
      canonicalKey: `github.com/${repository}`,
      locator: {
        source: "git-remote",
        remoteName: "origin",
        remoteUrl: `https://github.com/${repository}.git`,
      },
      provider: "github",
      displayName: repository,
    },
    defaultModelSelection: null,
    scripts: [],
    createdAt: "2026-07-01T00:00:00Z",
    updatedAt: "2026-07-01T00:00:00Z",
  }) as unknown as OrchestrationProjectShell;
const projects = [project("shop", "acme/shop"), project("site", "acme/site")];

const reference = (number: number, more: Json = {}): Json => ({
  projectId: "shop",
  host: "github.com",
  repository: "acme/shop",
  number,
  ...more,
});
const first = reference(1);
const second = reference(2);
const elsewhere = reference(1, { projectId: "site", repository: "acme/site" });
const look = [
  ask("pullRequestEpochs", first),
  ask("pullRequestListingEpochs", { refs: [first, second, elsewhere] }),
];
const summary = (more: Json = {}): Json => ({
  provider: "github",
  projectId: "shop",
  host: "github.com",
  repository: "acme/shop",
  number: 1,
  title: "A made-up change",
  url: "https://github.com/acme/shop/pull/1",
  baseBranch: "main",
  headBranch: "topic",
  state: "open",
  isDraft: false,
  author: null,
  createdAt: "2026-07-01T00:00:00.000Z",
  updatedAt: "2026-07-02T00:00:00.000Z",
  observedAt: 1,
  labels: [],
  comments: 0,
  additions: 1,
  deletions: 1,
  changedFiles: 1,
  ...more,
});
const read = (more: Json) =>
  ask("pullRequestDetailRead", { reference: first, summary: summary(more) });
const acted = (more: Json) =>
  ask("pullRequestActed", { ...first, succeeded: true, stack: false, ...more });

const pullRequestCases: ReadonlyArray<{ name: string; steps: ReadonlyArray<Step> }> = [
  {
    name: "writes",
    steps: [
      ...look,
      ask("pullRequestWritten", { ...first, succeeded: true }),
      ...look,
      ask("pullRequestWritten", { ...first, succeeded: false }),
      ...look,
      ask("pullRequestWritten", { ...elsewhere, succeeded: true }),
      ...look,
    ],
  },
  {
    name: "actions",
    steps: [
      acted({}),
      ...look,
      acted({ succeeded: false }),
      ...look,
      acted({ mergedAt: "2026-07-03T00:00:00.000Z" }),
      ...look,
      acted({ stack: true }),
      ...look,
    ],
  },
  {
    name: "the end of a turn",
    steps: [
      ask("orchestrationTurnEnded", { projectId: "shop" }),
      ...look,
      ask("orchestrationTurnEnded", { projectId: "unknown" }),
      ...look,
    ],
  },
  {
    name: "what is forgotten",
    steps: [
      ask("pullRequestsInvalidated", {}),
      ...look,
      ask("pullRequestsInvalidated", { reference: first }),
      ...look,
      ask("pullRequestsInvalidated", { reference: first, filesViewedOnly: true }),
      ...look,
      ask("orchestrationPullRequestForget", { reference: second }),
      ...look,
    ],
  },
  {
    name: "states that others saw",
    steps: [
      ask("pullRequestStateChanged", { host: "github.com", repository: "acme/shop", number: 7 }),
      read({}),
      read({}),
      read({ isDraft: true, updatedAt: "2026-07-03T00:00:00.000Z", observedAt: 2 }),
      read({ updatedAt: "2026-07-01T00:00:00.000Z", observedAt: 3 }),
      read({ state: "merged", updatedAt: "2026-07-04T00:00:00.000Z", observedAt: 4 }),
      read({ updatedAt: "2026-07-05T00:00:00.000Z", observedAt: 5 }),
      ...look,
    ],
  },
];

const unusedRegistry = Layer.mock(SourceControlProviderRegistry.SourceControlProviderRegistry)({
  resolveLink: () => undefined,
  resolveHandle: () => Effect.die("not asked for here"),
  get: () => Effect.succeed({} as SourceControlProvider["Service"]),
});
const layerPullRequests = Layer.mergeAll(
  Layer.mock(ServerSettings.ServerSettingsService)({
    getSettings: Effect.succeed(DEFAULT_SERVER_SETTINGS),
  }),
  Layer.succeed(
    PullRequestProviderRegistry.PullRequestProviderRegistry,
    PullRequestProviderRegistry.fromProviders([fakePullRequestProvider("github")]),
  ),
  unusedRegistry,
  Layer.mock(ProjectService.ProjectService)({
    listShells: (options) =>
      Effect.succeed(projects.filter(({ id }) => options?.projectIds?.includes(id) ?? true)),
    getShell: (projectId) =>
      Effect.succeed(Option.fromNullishOr(projects.find(({ id }) => id === projectId))),
  }),
  Layer.mock(RepositoryIdentityResolver.RepositoryIdentityResolver)({
    resolve: () => Effect.succeed(null),
  }),
  SourceControlRateLimit.layer,
  PullRequestFilesViewed.layer.pipe(Layer.provide(SqlitePersistence.layerMemory)),
  Layer.effect(PullRequestReadCache.PullRequestReadCache, PullRequestReadCache.make).pipe(
    Layer.provide(KeyValueStore.layerMemory),
    Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  ),
);

const recordPullRequests = Effect.fn("recordPullRequests")(function* ({
  name,
  steps,
}: (typeof pullRequestCases)[number]) {
  const service = yield* PullRequestService.make;
  const told: { revisions: Array<unknown>; merges: Array<unknown>; states: Array<unknown> } = {
    revisions: [],
    merges: [],
    states: [],
  };
  const layerTold = Layer.succeed(OrtresdInternal.OrtresdInternal, {
    "internal.pullRequests.refreshed": ({ readers, revision }: Json) =>
      Effect.sync(() => {
        if (readers === "pullRequests") told.revisions.push(revision);
      }),
  } as unknown as OrtresdInternal.OrtresdInternal["Service"]);
  const collect = <A>(events: Stream.Stream<A>, into: Array<unknown>) =>
    events.pipe(
      Stream.runForEach((event) => Effect.sync(() => into.push(event))),
      Effect.forkScoped,
    );
  yield* collect(yield* service.subscribeMerges, told.merges);
  yield* collect(yield* service.subscribeStateChanges, told.states);
  const ofPullRequests = yield* OrtresdPullRequests.makeHandlers.pipe(
    Effect.provide(layerTold),
    Effect.provideService(PullRequestService.PullRequestService, service),
  );
  const handlers = {
    ...ofPullRequests,
    // As `OrtresdBackgroundReads` and `OrtresdThreadTitles` answer them.
    orchestrationPullRequestForget: (payload: unknown) => service.invalidate(payload as never),
    orchestrationTurnEnded: (payload: unknown) =>
      service.refreshAfterTurn((payload as { projectId: never }).projectId),
  } as unknown as Handlers;
  yield* Effect.sleep("50 millis");
  const results: Array<unknown> = [];
  for (const step of steps) {
    const answered = answerOf(yield* Effect.exit(handlers[step.ask]!(step.payload)));
    yield* Effect.sleep("20 millis");
    const heard = Object.entries(told).flatMap(([kind, events]) =>
      events.length === 0 ? [] : [[kind, events.splice(0)] as const],
    );
    if (typeof answered.answer === "object" && answered.answer !== null) {
      Object.assign(answered.answer, { instance: 0 });
    }
    results.push({ ...answered, ...Object.fromEntries(heard) });
  }
  return { name, steps, results };
});

const HOUR = 3_600_000;
const FAR = 4_000_000 * HOUR;
const session = JSON.stringify({
  accessToken: "made-up-current",
  accessTokenExpiresAt: FAR,
  refreshToken: "made-up-refresh",
  refreshTokenExpiresAt: FAR,
});
const refreshed = {
  access_token: "made-up-next",
  expires_in: 28_800,
  refresh_token: "made-up-next-refresh",
  refresh_token_expires_in: 15_897_600,
};
interface AppCase {
  readonly name: string;
  readonly session: string | null;
  readonly reply: { readonly status: number; readonly body: unknown };
  readonly steps: ReadonlyArray<Step>;
}
const token = (more: Json = {}) => ask("githubAppToken", { host: "github.com", ...more });
const save = (value: unknown, host = "github.com") =>
  ask("githubAppSaveSignIn", { host, session: value });
const rejected = token({ rejected: "made-up-current" });
const good = { status: 200, body: refreshed };
const appCases: ReadonlyArray<AppCase> = [
  {
    name: "signed in",
    session,
    reply: good,
    steps: [token(), token({ rejected: "another" }), token({ host: "ghe.example.com" }), token()],
  },
  { name: "signed out", session: null, reply: good, steps: [token(), rejected] },
  { name: "a refused token", session, reply: good, steps: [rejected, rejected, token()] },
  {
    name: "a refresh that GitHub refuses",
    session,
    reply: { status: 200, body: { error: "bad_refresh_token" } },
    steps: [rejected, token()],
  },
  {
    name: "a GitHub that is away",
    session,
    reply: { status: 502, body: {} },
    steps: [rejected],
  },
  {
    name: "a sign-in and a sign-out",
    session: null,
    reply: good,
    steps: [save(session), token(), save("no session"), token(), save(null), token()],
  },
  {
    name: "no request",
    session,
    reply: good,
    steps: [
      ask("githubAppToken", {}),
      ask("githubAppSaveSignIn", { host: "github.com" }),
      save(1),
      token(),
    ],
  },
];

const recordApp = Effect.fn("recordApp")(function* (appCase: AppCase) {
  let requests: Array<unknown> = [];
  const http = HttpClient.make((request) =>
    Effect.sync(() => {
      const body = request.body._tag === "Uint8Array" ? request.body.body : new Uint8Array();
      const form = new URLSearchParams(new TextDecoder().decode(body));
      requests.push({ url: request.url, form: Object.fromEntries(form) });
      return HttpClientResponse.fromWeb(
        request,
        new Response(encoded(appCase.reply.body), {
          status: appCase.reply.status,
          headers: { "content-type": "application/json" },
        }),
      );
    }),
  );
  const host = TestSourceControlHost.layer({
    process: { run: () => Effect.succeed(TestSourceControlHost.processOutput("")) },
    settings: applyServerSettingsPatch(DEFAULT_SERVER_SETTINGS, {
      sourceControlHosts: {
        github: { signIns: appCase.session === null ? {} : { "github.com": appCase.session } },
      },
    }),
  });
  const layer = Layer.effect(
    SourceControlBuiltInDrivers.SourceControlDrivers,
    Effect.map(driver.make, (instance) => [{ driver, instance }]),
  ).pipe(
    Layer.provideMerge(host),
    Layer.provide(SourceControlRateLimit.layer),
    Layer.provide(NodeCrypto.layer),
    Layer.provide(FileSystem.layerNoop({})),
    Layer.provide(FeatureFlags.layerTest({ githubAppClientId: Option.some("Iv-made-up") })),
    Layer.provide(Layer.succeed(HttpClient.HttpClient, http)),
  );
  const run = Effect.gen(function* () {
    const handlers = (yield* OrtresdGitHubAppTokens.makeHandlers) as unknown as Handlers;
    const { settings } = yield* SourceControlHost.SourceControlHost;
    const results: Array<unknown> = [];
    for (const step of appCase.steps) {
      const answered = answerOf(yield* Effect.exit(handlers[step.ask]!(step.payload)));
      const github = (yield* settings.get).sourceControlHosts.github as
        | { signIns?: Record<string, string> }
        | undefined;
      const saved = github?.signIns?.["github.com"];
      const tokens = saved === undefined ? null : decoded(saved);
      results.push({
        ...answered,
        // Without the times, which count from now.
        saved: tokens && [tokens.accessToken, tokens.refreshToken],
        ...(requests.length === 0 ? {} : { requests }),
      });
      requests = [];
    }
    return { ...appCase, results };
  });
  return yield* run.pipe(Effect.scoped, Effect.provide(Layer.fresh(layer)));
});

const variable = (name: string, value: unknown, more: Json = {}) => ({
  name,
  value,
  sensitive: false,
  ...more,
});
const terminalSettings = {
  providerInstances: {
    plain: { driver: "codex", enabled: true, config: {} },
    codexHome: { driver: "codex", enabled: true, config: { homePath: "~/codex" } },
    codexShadow: {
      driver: "codex",
      enabled: true,
      config: { homePath: "~/codex", shadowHomePath: "~/shadow" },
    },
    codexVariables: {
      driver: "codex",
      enabled: true,
      environment: [
        variable("CODEX_HOME", "~/theirs"),
        variable("TOKEN", "made-up", { sensitive: true }),
        variable("FROM_VAULT", { provider: "vault", reference: "made/up" }),
        variable("GIVEN", "new"),
      ],
      config: { homePath: "~/codex" },
    },
    codexTheirs: {
      driver: "codex",
      enabled: true,
      environment: [variable("CODEX_HOME", "~/theirs")],
      config: {},
    },
    claude: { driver: "claudeAgent", enabled: true, config: {} },
    claudeHome: {
      driver: "claudeAgent",
      enabled: false,
      environment: [variable("CLAUDE_CONFIG_DIR", "theirs")],
      config: { homePath: "~/claude" },
    },
    broken: { driver: "codex", enabled: true, config: { homePath: 1 } },
    other: {
      driver: "opencode",
      enabled: true,
      environment: [variable("OTHER", "~/other")],
      config: { homePath: "~/ignored" },
    },
  },
};
const given = { GIVEN: "old", APPDIR: "/tmp/.mount_x", APPIMAGE: "/x.AppImage", KEPT: "kept" };
const asksForEnvironment = [
  ...Object.keys(terminalSettings.providerInstances).map((id) => ({
    providerInstanceId: id,
    env: given,
  })),
  { providerInstanceId: "plain", env: {} },
  { providerInstanceId: "codex", env: given },
  { providerInstanceId: "claudeAgent", env: given },
  { providerInstanceId: "unknown", env: given },
];
/** `~` stands for this folder. */
const home = NodePath.join(goldenHome, "user");
const named = (value: unknown): unknown =>
  JSON.parse(
    JSON.stringify(value).replaceAll("\\\\", "/").replaceAll(home.replaceAll("\\", "/"), "$"),
  );

const recordEnvironments = Effect.gen(function* () {
  const path = yield* Path.Path;
  const serverSettings = {
    getSettings: Effect.succeed({
      ...DEFAULT_SERVER_SETTINGS,
      ...terminalSettings,
    } as unknown as Settings),
  } as unknown as ServerSettings.ServerSettingsService["Service"];
  const encode = Schema.encodeEffect(TerminalError);
  return yield* Effect.forEach(asksForEnvironment, (input) =>
    Effect.gen(function* () {
      const resolved = yield* Effect.result(
        resolveProviderInstanceTerminalEnvironment({
          deriveProviderInstanceConfigMap,
          serverSettings,
          path,
          rawProviderInstanceId: input.providerInstanceId,
          env: input.env,
        }),
      );
      const answer = Result.isSuccess(resolved)
        ? { env: resolved.success }
        : { error: yield* encode(resolved.failure) };
      return { input, answer: named(answer) };
    }),
  );
}).pipe(Effect.provide(NodeServices.layer), Effect.provideService(HostProcess.HomeDirectory, home));

const golden = await Effect.runPromise(
  Effect.all(
    {
      pullRequests: Effect.forEach(
        pullRequestCases,
        (recorded) =>
          recordPullRequests(recorded).pipe(
            Effect.scoped,
            Effect.provide(Layer.fresh(layerPullRequests)),
          ),
        { concurrency: "unbounded" },
      ),
      app: Effect.forEach(appCases, recordApp, { concurrency: "unbounded" }),
      terminalSettings: Effect.succeed(terminalSettings),
      environments: recordEnvironments,
    },
    { concurrency: "unbounded" },
  ).pipe(Effect.provide(Logger.layer([]))),
);
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(
  `Recorded ${golden.pullRequests.length + golden.app.length} cases and ${golden.environments.length} environments.`,
);
