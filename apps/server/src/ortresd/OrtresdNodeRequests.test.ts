import { assert, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";
import * as TestClock from "effect/testing/TestClock";

import * as Duration from "effect/Duration";
import { GitCommandError } from "@ortres/contracts";

import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";
import { withLibraryWritePermit } from "../agentAssets/LibraryWritePermit.ts";
import * as AgentProfiles from "../agentProfiles/AgentProfileService.ts";
import * as EnvironmentTheme from "../environmentTheme.ts";
import * as Keybindings from "../keybindings.ts";
import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import { GitManager } from "../git/GitManager.ts";
import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as GitVcsDriver from "../vcs/GitVcsDriver.ts";
import * as VcsDriverRegistry from "../vcs/VcsDriverRegistry.ts";
import { VcsAutomaticFetchInterval } from "../vcs/VcsAutomaticFetchInterval.ts";
import { VcsAutoPullPolicy, VcsStatusBroadcaster } from "../vcs/VcsStatusBroadcaster.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdAcpManagement from "./OrtresdAcpManagement.ts";
import * as OrtresdAcpRegistry from "./OrtresdAcpRegistry.ts";
import * as OrtresdCheckoutGuard from "./OrtresdCheckoutGuard.ts";
import * as OrtresdClaudeInstances from "./OrtresdClaudeInstances.ts";
import * as OrtresdCodexInstances from "./OrtresdCodexInstances.ts";
import * as OrtresdDevices from "./OrtresdDevices.ts";
import * as OrtresdDispatch from "./OrtresdDispatch.ts";
import * as OrtresdInstallation from "./OrtresdInstallation.ts";
import * as OrtresdResetCredits from "./OrtresdResetCredits.ts";
import * as OrtresdMcpCallers from "./OrtresdMcpCallers.ts";
import * as OrtresdPortDiscovery from "./OrtresdPortDiscovery.ts";
import * as OrtresdPreviews from "./OrtresdPreviews.ts";
import * as OrtresdProjectClones from "./OrtresdProjectClones.ts";
import * as OrtresdSecrets from "./OrtresdSecrets.ts";
import * as OrtresdStorageCleanup from "./OrtresdStorageCleanup.ts";
import * as OrtresdTerminals from "./OrtresdTerminals.ts";
import * as OrtresdThreadCleanup from "./OrtresdThreadCleanup.ts";
import * as OrtresdThreadCredentials from "./OrtresdThreadCredentials.ts";
import * as OrtresdProviderInstances from "./OrtresdProviderInstances.ts";
import * as OrtresdProviderRefresh from "./OrtresdProviderRefresh.ts";
import * as OrtresdThreadAgents from "./OrtresdThreadAgents.ts";
import * as OrtresdThreadTitles from "./OrtresdThreadTitles.ts";
import * as OrtresdUsagePlan from "./OrtresdUsagePlan.ts";
import * as OrtresdWorkflowCheck from "./OrtresdWorkflowCheck.ts";
import * as SourceControlProviderRegistry from "../sourceControl/SourceControlProviderRegistry.ts";
import * as SourceControlBuiltInDrivers from "../sourceControl/builtInDrivers.ts";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as ServerConfig from "../config.ts";
import * as ServiceLauncherClient from "../cloud/serviceLauncherClient.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";
import * as TaskFolders from "../workspace/TaskFolders.ts";
import * as WorkspaceEntries from "../workspace/WorkspaceEntries.ts";
import * as OrtresdProviderUpdate from "./OrtresdProviderUpdate.ts";
import * as OrtresdNodeRequests from "./OrtresdNodeRequests.ts";

type Subscription = Queue.Queue<OrtresdInternal.NodeRequest, Cause.Done>;
interface Answer {
  readonly id: number;
  readonly exit: OrtresdInternal.NodeAnswerExit;
}

const encodeAnswer = Schema.encodeEffect(Schema.toCodecJson(OrtresdInternal.NodeAnswerExit));

/** A stand-in for ortresd: each subscription is a queue the test feeds, and answers queue up. */
const makeFakeOrtresd = Effect.gen(function* () {
  const subscriptions = yield* Queue.unbounded<Subscription>();
  const answers = yield* Queue.unbounded<Answer>();
  const deferral = { _tag: "OrtresdDefer" };
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        "internal.ping": () => Effect.succeed("pong" as const),
        "internal.ticks": () => Stream.empty,
        "internal.vcs.streamBranchStatus": () => Stream.never,
        "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
        "internal.vcs.streamBranchChanges": () => Stream.never,
        "internal.vcs.readLocalStatus": () => Effect.die(deferral),
        "internal.vcs.readRemoteDetails": () => Effect.die(deferral),
        "internal.vcs.readRemoteStatus": () => Effect.die(deferral),
        "internal.vcs.streamStatus": () => Stream.die(deferral),
        "internal.vcs.getStatus": () => Effect.die(deferral),
        "internal.vcs.refreshStatus": () => Effect.die(deferral),
        "internal.vcs.refreshLocalStatus": () => Effect.die(deferral),
        "internal.vcs.refreshPullRequestStatus": () => Effect.die(deferral),
        "internal.vcs.refreshAfterCheckout": () => Effect.die(deferral),
        "internal.projects.forgetRepositoryIdentities": () => Effect.succeed(null),
        "internal.lifecycle.publish": () => Effect.succeed(null),
        "internal.vcs.nodeRequests": () =>
          Stream.unwrap(
            Effect.gen(function* () {
              const requests: Subscription = yield* Queue.unbounded<
                OrtresdInternal.NodeRequest,
                Cause.Done
              >();
              yield* Queue.offer(subscriptions, requests);
              return Stream.fromQueue(requests);
            }),
          ),
        // The test client passes values as they are, where the real one encodes them first.
        "internal.vcs.answer": (answer) =>
          encodeAnswer(answer.exit).pipe(
            Effect.orDie,
            Effect.andThen(Queue.offer(answers, answer)),
            Effect.as(null),
          ),
      }),
    ),
  );
  return { client, subscriptions, answers };
});

const serving = (handlers: OrtresdNodeRequests.NodeRequestHandlers) =>
  Effect.gen(function* () {
    const fake = yield* makeFakeOrtresd;
    yield* OrtresdNodeRequests.serve(handlers).pipe(
      Effect.provideService(OrtresdInternal.OrtresdInternal, fake.client),
      Effect.forkScoped,
    );
    return fake;
  });

it.effect("answers each request by id and fails unknown ones", () =>
  Effect.gen(function* () {
    const fake = yield* serving({
      double: (payload) => Effect.succeed(Number(payload) * 2),
      broken: () => Effect.die("no"),
    });
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, { id: 1, tag: "double", payload: 21 });
    assert.deepStrictEqual(yield* Queue.take(fake.answers), {
      id: 1,
      exit: { _tag: "Success", value: 42 },
    });
    for (const [id, tag, text] of [
      [2, "nope", "Unknown request from ortresd: nope"],
      [3, "toString", "Unknown request from ortresd: toString"],
      [4, "broken", "no"],
    ] as const) {
      yield* Queue.offer(requests, { id, tag, payload: null });
      const answer = yield* Queue.take(fake.answers);
      assert.strictEqual(answer.id, id);
      assert.strictEqual(answer.exit._tag, "Failure");
      if (answer.exit._tag === "Failure") assert.include(answer.exit.cause[0]?.defect, text);
    }
  }).pipe(Effect.scoped),
);

it.effect("fails a request at once whose answer cannot be sent", () =>
  Effect.gen(function* () {
    const fake = yield* serving({ gap: () => Effect.succeed({ known: 1, gap: undefined }) });
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, { id: 1, tag: "gap", payload: null });
    const answer = yield* Queue.take(fake.answers);
    assert.deepStrictEqual(answer, {
      id: 1,
      exit: { _tag: "Failure", cause: [{ _tag: "Die", defect: "Error: The answer is not JSON" }] },
    });
  }).pipe(Effect.scoped),
);

it.effect("subscribes again once ortresd ends the stream", () =>
  Effect.gen(function* () {
    const fake = yield* serving({ echo: Effect.succeed });
    yield* Queue.end(yield* Queue.take(fake.subscriptions));
    yield* TestClock.adjust("1 second");
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, { id: 7, tag: "echo", payload: "again" });
    assert.deepStrictEqual(yield* Queue.take(fake.answers), {
      id: 7,
      exit: { _tag: "Success", value: "again" },
    });
  }).pipe(Effect.scoped),
);

it.effect("gives up on a request that does not finish, and runs at most 8 at once", () =>
  Effect.gen(function* () {
    let running = 0;
    const started = yield* Queue.unbounded<number>();
    const fake = yield* serving({
      hang: (payload) =>
        Effect.sync(() => running++).pipe(
          Effect.andThen(Queue.offer(started, Number(payload))),
          Effect.andThen(Effect.never),
          Effect.ensuring(Effect.sync(() => running--)),
        ),
    });
    const requests = yield* Queue.take(fake.subscriptions);
    for (let id = 1; id <= 9; id++) {
      yield* Queue.offer(requests, { id, tag: "hang", payload: id });
    }
    for (let i = 0; i < 8; i++) yield* Queue.take(started);
    assert.strictEqual(running, 8);
    const ninth = yield* Deferred.make<number>();
    yield* Queue.take(started).pipe(
      Effect.flatMap((id) => Deferred.succeed(ninth, id)),
      Effect.forkScoped,
    );
    yield* TestClock.adjust("40 seconds");
    const answer = yield* Queue.take(fake.answers);
    assert.strictEqual(answer.exit._tag, "Failure");
    if (answer.exit._tag === "Failure") {
      assert.include(answer.exit.cause[0]?.defect, "hang did not finish in time");
    }
    // A slot freed, so the ninth request starts.
    assert.strictEqual(yield* Deferred.await(ninth), 9);
  }).pipe(Effect.scoped),
);

it.effect("renews and releases a lease while every slot waits", () =>
  Effect.gen(function* () {
    const started = yield* Queue.unbounded<number>();
    const fake = yield* serving({
      hang: (payload) => Queue.offer(started, Number(payload)).pipe(Effect.andThen(Effect.never)),
      vcsWriteLeaseRenew: () => Effect.succeed(true),
      vcsWriteRelease: () => Effect.succeed(null),
      acpRegistryUninstallLeaseRenew: () => Effect.succeed(true),
      acpRegistryUninstallLeaseRelease: () => Effect.succeed(null),
    });
    const requests = yield* Queue.take(fake.subscriptions);
    for (let id = 1; id <= 9; id++) {
      yield* Queue.offer(requests, { id, tag: "hang", payload: id });
    }
    for (let i = 0; i < 8; i++) yield* Queue.take(started);
    for (const [id, tag] of [
      [10, "vcsWriteLeaseRenew"],
      [11, "vcsWriteRelease"],
      [12, "acpRegistryUninstallLeaseRenew"],
      [13, "acpRegistryUninstallLeaseRelease"],
    ] as const) {
      yield* Queue.offer(requests, { id, tag, payload: null });
      const answer = yield* Queue.take(fake.answers);
      assert.strictEqual(answer.id, id);
      assert.strictEqual(answer.exit._tag, "Success");
    }
  }).pipe(Effect.scoped),
);

it.effect("pullRequestStatus completes ortresd's details through GitManager", () =>
  Effect.gen(function* () {
    const details = {
      isRepo: true,
      hasPrimaryRemote: true,
      defaultBranch: "main",
      isDefaultBranch: false,
      branch: "feature",
      upstreamRef: "origin/feature",
      hasUpstream: true,
      aheadCount: 2,
      behindCount: 1,
      aheadOfDefaultCount: 3,
    };
    const calls: Array<unknown> = [];
    const handlers = yield* OrtresdNodeRequests.makeHandlers.pipe(
      Effect.provide(Path.layer),
      Effect.provide(
        layerHandlerServices({
          git: {
            remoteStatus: (input, options) =>
              Effect.sync(() => {
                calls.push({ input, options });
                return {
                  hasUpstream: true,
                  aheadCount: 2,
                  behindCount: 1,
                  aheadOfDefaultCount: 0,
                  pr: null,
                };
              }),
          },
        }),
      ),
    );
    const answer = yield* handlers.pullRequestStatus({ cwd: "/repo", details });
    assert.deepStrictEqual(answer, {
      hasUpstream: true,
      aheadCount: 2,
      behindCount: 1,
      aheadOfDefaultCount: 0,
      pr: null,
    });
    assert.deepStrictEqual(calls, [
      { input: { cwd: "/repo" }, options: { refreshUpstream: false, statusDetails: details } },
    ]);
    const invalid = yield* Effect.exit(handlers.pullRequestStatus({ cwd: "/repo" }));
    assert.strictEqual(invalid._tag, "Failure");
    yield* handlers.pullRequestStatus({ cwd: "/repo", details, refreshMissingPullRequest: true });
    assert.deepStrictEqual(calls[1], {
      input: { cwd: "/repo" },
      options: { refreshUpstream: false, statusDetails: details, refreshMissingPullRequest: true },
    });
  }),
);

const localStatus = {
  isRepo: true,
  hasPrimaryRemote: true,
  isDefaultRef: true,
  refName: "main",
  hasWorkingTreeChanges: false,
  workingTree: { files: [], insertions: 0, deletions: 0 },
};

/** What the handlers use, each a stub unless the test overrides it. */
const layerHandlerServices = (options: {
  readonly git?: Partial<GitManager["Service"]>;
  readonly driver?: Partial<GitVcsDriver.GitVcsDriver["Service"]>;
  readonly workflow?: Partial<GitWorkflowService.GitWorkflowService["Service"]>;
  readonly agentProfiles?: Partial<AgentProfiles.AgentProfileService["Service"]>;
  readonly keybindings?: Partial<Keybindings.Keybindings["Service"]>;
  readonly settings?: Partial<ServerSettings.ServerSettingsService["Service"]>;
  readonly autoPull?: (cwd: string) => boolean;
  readonly shouldRun?: (cwd: string) => boolean;
  readonly fetchInterval?: Duration.Duration;
}) =>
  Layer.mergeAll(
    Layer.mock(GitManager)({ invalidateStatus: () => Effect.void, ...options.git }),
    Layer.mock(GitVcsDriver.GitVcsDriver)({ ...options.driver }),
    Layer.mock(GitWorkflowService.GitWorkflowService)({ ...options.workflow }),
    Layer.mock(VcsDriverRegistry.VcsDriverRegistry)({}),
    Layer.mock(AgentProfiles.AgentProfileService)({ ...options.agentProfiles }),
    Layer.mock(Keybindings.Keybindings)({ ...options.keybindings }),
    Layer.mock(ServerSettings.ServerSettingsService)({ ...options.settings }),
    Layer.mock(BackgroundPolicy.BackgroundPolicy)({
      shouldRunScopeWork: (scope) =>
        Effect.succeed(scope.type === "vcs-status" && (options.shouldRun?.(scope.cwd) ?? false)),
    }),
    Layer.succeed(VcsAutoPullPolicy, {
      isEnabled: (cwd) => Effect.succeed(options.autoPull?.(cwd) ?? false),
    }),
    Layer.succeed(
      VcsAutomaticFetchInterval,
      Effect.succeed(options.fetchInterval ?? Duration.seconds(30)),
    ),
  );

it.effect("statusPolicy and fetchForStatus answer from this server's settings and fetch", () =>
  Effect.gen(function* () {
    const fetched: Array<unknown> = [];
    const handlers = yield* OrtresdNodeRequests.makeHandlers.pipe(
      Effect.provide(Path.layer),
      Effect.provide(
        layerHandlerServices({
          fetchInterval: Duration.seconds(5),
          shouldRun: (cwd) => cwd === "/active",
          driver: {
            readStatusRemoteHead: (cwd, options) =>
              Effect.sync(() => {
                fetched.push({ cwd, options });
                return cwd === "/repo"
                  ? { branchRef: "refs/heads/main\n", upstreamRemoteName: "origin" }
                  : null;
              }),
          },
        }),
      ),
    );
    assert.deepStrictEqual(yield* handlers.statusPolicy({ demandCwds: [] }), {
      fetchIntervalMs: 5_000,
      shouldRun: false,
    });
    assert.deepStrictEqual(yield* handlers.statusPolicy({ demandCwds: ["/idle", "/active"] }), {
      fetchIntervalMs: 5_000,
      shouldRun: true,
    });
    assert.deepStrictEqual(yield* handlers.fetchForStatus({ cwd: "/repo" }), {
      branchRef: "refs/heads/main\n",
      upstreamRemoteName: "origin",
    });
    assert.strictEqual(yield* handlers.fetchForStatus({ cwd: "/gone" }), null);
    assert.deepStrictEqual(fetched[0], { cwd: "/repo", options: { refreshUpstream: true } });
  }),
);

it.effect(
  "autoPull pulls only under the policy, on the default branch, and reports a failed pull",
  () =>
    Effect.gen(function* () {
      const pulls: Array<string> = [];
      let failPull = false;
      let invalidated = 0;
      const handlers = yield* OrtresdNodeRequests.makeHandlers.pipe(
        Effect.provide(Path.layer),
        Effect.provide(
          layerHandlerServices({
            autoPull: (cwd) => cwd === "/enabled",
            workflow: {
              invalidateLocalStatus: () => Effect.void,
              invalidateStatus: () => Effect.sync(() => void invalidated++),
              localStatus: () => Effect.succeed(localStatus),
              pullCurrentBranch: (cwd) =>
                failPull
                  ? Effect.fail(
                      new GitCommandError({
                        operation: "pull",
                        command: "git pull",
                        cwd,
                        detail: "refused",
                      }),
                    )
                  : Effect.sync(() => {
                      pulls.push(cwd);
                      return {
                        status: "pulled" as const,
                        refName: "main",
                        upstreamRef: "origin/main",
                      };
                    }),
            },
          }),
        ),
      );
      const pull = (policyCwds: ReadonlyArray<string>, branch: string | null = "main") =>
        handlers.autoPull({ cwd: "/repo", branch, policyCwds });
      assert.deepStrictEqual(yield* pull(["/disabled"]), { attempted: false, pulled: false });
      assert.deepStrictEqual(yield* pull(["/disabled", "/enabled"], "other"), {
        attempted: false,
        pulled: false,
      });
      assert.deepStrictEqual(yield* pull(["/enabled"]), { attempted: true, pulled: true });
      assert.deepStrictEqual(pulls, ["/repo"]);
      assert.strictEqual(invalidated, 1);
      failPull = true;
      assert.deepStrictEqual(yield* pull(["/enabled"]), { attempted: true, pulled: false });
    }),
);

it.effect("the handlers ortresd's requests are served by include the publish refresh", () =>
  Effect.gen(function* () {
    const fake = yield* makeFakeOrtresd;
    const published: Array<string> = [];
    const registry = Layer.effectDiscard(
      Effect.gen(function* () {
        const projects = yield* OrtresdProjectClones.OrtresdProjectClones;
        yield* projects.register({
          create: () => Effect.die("not asked"),
          done: () => Effect.die("not asked"),
          published: ({ cwd }) =>
            Effect.sync(() => {
              published.push(cwd);
            }),
        });
      }),
    ).pipe(Layer.provideMerge(OrtresdProjectClones.layer));
    yield* Layer.build(
      OrtresdNodeRequests.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            layerHandlerServices({}),
            registry,
            Layer.mock(PullRequestService.PullRequestService)({
              subscribeRefreshes: Stream.never,
              subscribeLinkedThreadRefreshes: Stream.never,
            }),
            Layer.mock(TaskFolders.TaskFolders)({}),
            Layer.mock(EnvironmentTheme.EnvironmentThemeService)({}),
            Layer.mock(WorkspaceEntries.WorkspaceEntries)({}),
            ManagedPolicy.layerTest(),
            ServerConfig.layerTest("/work/repo", { prefix: "ortres-node-requests-" }).pipe(
              Layer.provideMerge(NodeServices.layer),
            ),
            OrtresdAcpManagement.layer,
            OrtresdSecrets.layer,
            OrtresdAcpRegistry.layer,
            Layer.mergeAll(OrtresdClaudeInstances.layer, OrtresdCodexInstances.layer),
            OrtresdInstallation.layer,
            OrtresdProviderUpdate.layer,
            OrtresdResetCredits.layer,
            OrtresdCheckoutGuard.layer,
            OrtresdUsagePlan.layer,
            OrtresdWorkflowCheck.layer,
            OrtresdPortDiscovery.layer,
            OrtresdPreviews.layer,
            OrtresdDevices.layer,
            OrtresdDispatch.layer,
            OrtresdTerminals.layer,
            Layer.mergeAll(
              OrtresdStorageCleanup.layer,
              OrtresdThreadCleanup.layer,
              OrtresdThreadCredentials.layer,
              OrtresdMcpCallers.layer,
              OrtresdThreadAgents.layer,
              OrtresdThreadTitles.layer,
              OrtresdProviderInstances.layer,
              OrtresdProviderRefresh.layer,
            ),
            Layer.succeed(SourceControlBuiltInDrivers.SourceControlDrivers, []),
            Layer.mock(UsageLimitSources.UsageLimitSources)({}),
            Layer.mergeAll(
              Layer.mock(ProviderRegistry.ProviderRegistry)({}),
              Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({}),
              Layer.mock(ServiceLauncherClient.ServiceLauncherClient)({
                managed: false,
                protocol: undefined,
              }),
              DesktopHostChannel.layerTest(),
            ),
            Layer.mergeAll(
              Layer.mock(PairingGrantStore.PairingGrantStore)({}),
              Layer.mock(SessionStore.SessionStore)({
                cookieName: "test",
                legacyCookieName: undefined,
              }),
            ),
            Layer.mock(VcsStatusBroadcaster)({}),
            Layer.mock(SourceControlProviderRegistry.SourceControlProviderRegistry)({
              resolveLink: () => undefined,
            }),
            Layer.succeed(OrtresdInternal.OrtresdInternal, fake.client),
            Layer.mock(OrtresdInternal.OrtresdThreadCalls)({}),
          ),
        ),
      ),
    );
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, {
      id: 1,
      tag: "sourceControlPublished",
      payload: { cwd: "/work/repo" },
    });
    const answer = yield* Queue.take(fake.answers);
    assert.deepStrictEqual(answer.exit, { _tag: "Success", value: null });
    assert.deepStrictEqual(published, ["/work/repo"]);
  }).pipe(Effect.scoped),
);

it.effect("file leases hold the library permit, the agent profile folder and the settings", () =>
  Effect.gen(function* () {
    const folder: Array<string> = [];
    const settings: Array<string> = [];
    const record =
      (log: Array<string>) =>
      <A, E, R>(effect: Effect.Effect<A, E, R>) =>
        Effect.sync(() => void log.push("locked")).pipe(
          Effect.andThen(effect),
          Effect.ensuring(Effect.sync(() => void log.push("free"))),
        );
    const handlers = yield* OrtresdNodeRequests.makeHandlers.pipe(
      Effect.provide(Path.layer),
      Effect.provide(
        layerHandlerServices({
          agentProfiles: { withFolderLock: record(folder) },
          settings: { withExternalWrite: record(settings) },
        }),
      ),
    );
    yield* handlers.vcsWriteLease({ leaseId: "a", cwd: "", lock: "library" });
    const install = yield* Effect.forkChild(withLibraryWritePermit(Effect.succeed("installed")));
    yield* handlers.vcsWriteLease({ leaseId: "b", cwd: "", lock: "agentProfiles" });
    assert.isUndefined(install.pollUnsafe());
    assert.deepStrictEqual(folder, ["locked"]);
    yield* handlers.vcsWriteRelease({ leaseId: "b" });
    assert.deepStrictEqual(folder, ["locked", "free"]);
    assert.deepStrictEqual(settings, []);
    yield* handlers.vcsWriteLease({ leaseId: "c", cwd: "", lock: "settings" });
    assert.deepStrictEqual(settings, ["locked"]);
    yield* handlers.vcsWriteRelease({ leaseId: "c" });
    assert.deepStrictEqual(settings, ["locked", "free"]);
    yield* handlers.vcsWriteRelease({ leaseId: "a" });
    assert.strictEqual(yield* Fiber.join(install), "installed");
  }).pipe(Effect.scoped),
);

it.effect("lets the rebuild of providers after a secret check take its time", () =>
  Effect.gen(function* () {
    const started = yield* Deferred.make<void>();
    const fake = yield* serving({
      applySecret: () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Effect.sleep("2 minutes")),
          Effect.as(null),
        ),
    });
    const requests = yield* Queue.take(fake.subscriptions);
    yield* Queue.offer(requests, { id: 1, tag: "applySecret", payload: null });
    yield* Deferred.await(started);
    yield* TestClock.adjust("2 minutes");
    assert.deepStrictEqual(yield* Queue.take(fake.answers), {
      id: 1,
      exit: { _tag: "Success", value: null },
    });
  }).pipe(Effect.scoped),
);
