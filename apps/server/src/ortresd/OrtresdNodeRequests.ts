import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import { VcsStatusRemoteResult } from "@ortres/contracts";

import { libraryWritePermit } from "../agentAssets/LibraryWritePermit.ts";
import * as AgentProfiles from "../agentProfiles/AgentProfileService.ts";
import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import { GitManager } from "../git/GitManager.ts";
import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as Keybindings from "../keybindings.ts";
import * as GitVcsDriver from "../vcs/GitVcsDriver.ts";
import * as VcsDriverRegistry from "../vcs/VcsDriverRegistry.ts";
import { VcsAutomaticFetchInterval } from "../vcs/VcsAutomaticFetchInterval.ts";
import { VcsAutoPullPolicy } from "../vcs/VcsStatusBroadcaster.ts";
import * as ServerSettings from "../serverSettings.ts";
import { withWorkspaceLease } from "../workspace/workspaceLease.ts";
import * as OrtresdAcpManagement from "./OrtresdAcpManagement.ts";
import * as OrtresdAcpRegistry from "./OrtresdAcpRegistry.ts";
import * as OrtresdBackgroundReads from "./OrtresdBackgroundReads.ts";
import * as OrtresdCheckoutGuard from "./OrtresdCheckoutGuard.ts";
import * as OrtresdDatabaseStorage from "./OrtresdDatabaseStorage.ts";
import * as OrtresdDevices from "./OrtresdDevices.ts";
import * as OrtresdDispatch from "./OrtresdDispatch.ts";
import * as OrtresdGitHubAppTokens from "./OrtresdGitHubAppTokens.ts";
import * as OrtresdClaudeInstances from "./OrtresdClaudeInstances.ts";
import * as OrtresdCodexInstances from "./OrtresdCodexInstances.ts";
import * as OrtresdHostFeeds from "./OrtresdHostFeeds.ts";
import * as OrtresdInstallation from "./OrtresdInstallation.ts";
import * as OrtresdInference from "./OrtresdInference.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdLocalEngines from "./OrtresdLocalEngines.ts";
import * as OrtresdMcpCallers from "./OrtresdMcpCallers.ts";
import * as OrtresdOrchestration from "./OrtresdOrchestration.ts";
import * as OrtresdOrchestrationHost from "./OrtresdOrchestrationHost.ts";
import * as OrtresdPeerLinks from "./OrtresdPeerLinks.ts";
import * as OrtresdPortDiscovery from "./OrtresdPortDiscovery.ts";
import * as OrtresdPreviews from "./OrtresdPreviews.ts";
import * as OrtresdProjectClones from "./OrtresdProjectClones.ts";
import * as OrtresdProviderInstances from "./OrtresdProviderInstances.ts";
import * as OrtresdProviderRefresh from "./OrtresdProviderRefresh.ts";
import * as OrtresdProviderUpdate from "./OrtresdProviderUpdate.ts";
import * as OrtresdPullRequests from "./OrtresdPullRequests.ts";
import * as OrtresdResetCredits from "./OrtresdResetCredits.ts";
import * as OrtresdReviewGuides from "./OrtresdReviewGuides.ts";
import * as OrtresdSecrets from "./OrtresdSecrets.ts";
import * as OrtresdSelfUpdate from "./OrtresdSelfUpdate.ts";
import * as OrtresdServerConfig from "./OrtresdServerConfig.ts";
import * as OrtresdSourceControlDiscovery from "./OrtresdSourceControlDiscovery.ts";
import * as OrtresdStackedActions from "./OrtresdStackedActions.ts";
import * as OrtresdStorageCleanup from "./OrtresdStorageCleanup.ts";
import * as OrtresdScheduledTasks from "./OrtresdScheduledTasks.ts";
import * as OrtresdTerminals from "./OrtresdTerminals.ts";
import * as OrtresdThreadAgents from "./OrtresdThreadAgents.ts";
import * as OrtresdThreadCleanup from "./OrtresdThreadCleanup.ts";
import * as OrtresdThreadCredentials from "./OrtresdThreadCredentials.ts";
import * as OrtresdThreadTitles from "./OrtresdThreadTitles.ts";
import * as OrtresdTriage from "./OrtresdTriage.ts";
import * as OrtresdUsageLimits from "./OrtresdUsageLimits.ts";
import * as OrtresdUsagePlan from "./OrtresdUsagePlan.ts";
import * as OrtresdWorkflowCheck from "./OrtresdWorkflowCheck.ts";
import * as OrtresdWorkflows from "./OrtresdWorkflows.ts";
import * as OrtresdWorkspaceEntries from "./OrtresdWorkspaceEntries.ts";
import * as OrtresdWorktreePlans from "./OrtresdWorktreePlans.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

/** What this server runs when ortresd asks, by request tag. On a failure ortresd hands the work back. */
export type NodeRequestHandlers = Readonly<
  Record<string, (payload: unknown) => Effect.Effect<unknown>>
>;

const CONCURRENCY = 8;
/** Past ortresd's own 35 s wait, so a stuck request cannot hold a slot for good. */
const HANDLER_TIMEOUT = Duration.seconds(40);
/**
 * No deadline: killing git mid-checkout would strand a half-updated tree, and a command cut off
 * here would leave ortresd not knowing whether it happened.
 */
const UNBOUNDED_TAGS: ReadonlySet<string> = new Set([
  "autoPull",
  "terminalRestoreWorktree",
  "orchestrationDispatch",
  "storageCleanupThreadRecords",
  // The model has its own limit, of many minutes.
  "reviewGuideWrite",
  "orchestrationTitle",
  "orchestrationBranchName",
  "stackedActionPullRequestText",
  "stackedActionCommitText",
  // It stops the agents that ortresd runs, which can take longer.
  "orchestrationPromptCommand",
  // It re-reads the limits until they are fresh.
  "providerResetCreditConfirm",
  // A probe may first install the agent.
  "orchestrationProviderRefresh",
  "providerRefreshPrepare",
  "providerRefreshRun",
  // It waits for a running update.
  "providerExecutionHold",
  // An update waits for others and for running provider work.
  "providerUpdateStart",
  "providerUpdateFinish",
  // It waits up to two minutes for the first probe.
  "orchestrationClaudeModels",
  // It may resolve an executable, wait for sign-in to idle or trigger a catalog refresh.
  "orchestrationAntigravity",
  // It may first install the agent.
  "orchestrationAgentResolve",
  // A user is reading what the page asks for; it ends when its operation closes.
  "acpManagementUrlAuth",
  // The provider has changed by then, and a probe may first install the agent.
  "acpManagementConfigured",
  "acpManagementRefresh",
  // It rebuilds and probes provider instances. ortresd waits five minutes for it.
  "applySecret",
  ...OrtresdWorkflows.REQUESTS,
]);
/**
 * Answered beside the slots. Requests that wait for a lock may fill all of them, and the holder
 * of that lock must still be able to renew it and give it back.
 */
const SLOTLESS_TAGS: ReadonlySet<string> = new Set([
  "vcsWriteLeaseRenew",
  "vcsWriteRelease",
  "acpRegistryUninstallLeaseRenew",
  "acpRegistryUninstallLeaseRelease",
  "acpRegistryPrepareLeaseRenew",
  "acpRegistryPrepareLeaseRelease",
  // It only waits for the session mutation permit, whose holder still asks for slots.
  "acpManagementDeleteLease",
  "acpManagementDeleteLeaseRenew",
  "acpManagementDeleteLeaseRelease",
  "acpManagementClose",
  "acpManagementUrlAuth",
  // An update waits for these, and they wait for nothing of ortresd's.
  "selfUpdateRequestLauncher",
  "selfUpdateDesktopControl",
  "selfUpdateInstallHold",
  "selfUpdateInstallHoldRenew",
  "selfUpdateInstallHoldRelease",
  "providerInstallHoldRenew",
  "providerInstallHoldRelease",
  // It waits for an update, and what the update waits for must still be answered.
  "providerExecutionHold",
  "providerExecutionHoldRenew",
  "providerExecutionHoldRelease",
  // Updates wait long, and each must still be able to renew.
  "providerUpdateStart",
  "providerUpdateRenew",
  "providerUpdateFinish",
  // They wait for nothing, and a user is waiting for them to stop a server.
  "previewServerState",
  "previewCommandStop",
  // It ends by itself, and a user is waiting for the tab to close.
  "previewBeforeClose",
  "previewClearProfile",
  // ortresd asks these while it holds a workspace lease.
  "storageCleanupSettings",
  "storageCleanupIsLive",
  "storageCleanupPullRequest",
  // A command can wait on ortresd, which asks back for slots: a due task's launch prepares
  // its worktree.
  "orchestrationDispatch",
  // ortresd asks it before every tick.
  "scheduledTaskReady",
  // Every tool call ortresd answers waits for it, and it only reads.
  "mcpCaller",
  // A save asks these in turn while its caller counts.
  "scheduledTaskProjectFolder",
  "scheduledTaskConsumeSecret",
  "scheduledTaskWebhookOrigin",
  // A probe waits for it, and what holds the slots can wait for a probe.
  "inferenceSettings",
  "usageLimitSettings",
  // It rebuilds provider instances, whose installs and probes can wait for a slot.
  "applySecret",
  // It would hold its slot while a model writes.
  "reviewGuideWrite",
  "orchestrationTitle",
  "orchestrationBranchName",
  "stackedActionPullRequestText",
  "stackedActionCommitText",
  // A link request waits for these, and they wait for no other request of ortresd's.
  "peerLinksEnabled",
  "peerLinkProbeFailure",
  // Opening and closing a session waits for them, and they wait for nothing of ortresd's.
  "orchestrationAntigravity",
  "orchestrationClaude",
  "orchestrationClaudeModels",
  "orchestrationCodex",
  "orchestrationCredentials",
  "orchestrationCursorKey",
  "orchestrationSdkWorker",
  "orchestrationSettings",
  "orchestrationSignInChanging",
  // They wait for ortresd or for an agent.
  "orchestrationPromptCommand",
  "orchestrationProviderRefresh",
  "providerRefreshPrepare",
  "providerRefreshRun",
  "providerResetCreditConfirm",
  // A sweep makes many at once, which must not keep a user's request waiting. They wait for no
  // other request of ortresd's.
  "orchestrationPullRequestRead",
  "orchestrationBranchPullRequest",
  "orchestrationAgentResolve",
  // It waits for nothing, and what fills the slots can wait for an agent.
  "orchestrationAgentEvents",
  ...OrtresdWorkflows.REQUESTS,
]);
const RETRY_BASE = Duration.seconds(1);
const RETRY_MAX = Duration.seconds(30);
/** A subscription that lasted this long was healthy, so the next retry starts over. */
const HEALTHY_AFTER = Duration.seconds(10);

const retryDelay = (failures: number) =>
  Duration.min(
    Duration.millis(Duration.toMillis(RETRY_BASE) * 2 ** Math.max(0, failures - 1)),
    RETRY_MAX,
  );

const answerOf = (exit: Exit.Exit<unknown>): OrtresdInternal.NodeAnswerExit =>
  Exit.isSuccess(exit)
    ? { _tag: "Success", value: exit.value ?? null }
    : { _tag: "Failure", cause: [{ _tag: "Die", defect: Cause.pretty(exit.cause) }] };

/**
 * Answers ortresd's requests for as long as the scope lives. ortresd sends them
 * on a stream this server subscribes to; the subscription is renewed whenever
 * it ends, as when ortresd restarts the socket or another subscriber replaces it.
 */
export const serve = Effect.fn("OrtresdNodeRequests.serve")(function* (
  handlers: NodeRequestHandlers,
) {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const slots = yield* Semaphore.make(CONCURRENCY);
  const send = (request: OrtresdInternal.NodeRequest, exit: Exit.Exit<unknown>) =>
    ortresd["internal.vcs.answer"]({ id: request.id, exit: answerOf(exit) });
  const handle = (request: OrtresdInternal.NodeRequest) => {
    const handler = Object.hasOwn(handlers, request.tag) ? handlers[request.tag] : undefined;
    const run =
      handler === undefined
        ? Effect.die(`Unknown request from ortresd: ${request.tag}`)
        : UNBOUNDED_TAGS.has(request.tag)
          ? Effect.suspend(() => handler(request.payload))
          : Effect.suspend(() => handler(request.payload)).pipe(
              Effect.timeoutOrElse({
                duration: HANDLER_TIMEOUT,
                orElse: () => Effect.die(`${request.tag} did not finish in time`),
              }),
            );
    const answer = Effect.exit(run).pipe(
      Effect.flatMap((exit) => send(request, exit)),
      // An answer that is no JSON, such as one with an `undefined` field, is never sent. Without
      // another, ortresd waits until it gives up.
      Effect.catchCause(() =>
        send(request, Exit.die("The answer is not JSON")).pipe(
          Effect.andThen(
            Effect.logWarning("An answer for ortresd is not JSON", { tag: request.tag }),
          ),
          // Not the cause, here and below: requests and answers can hold secrets.
          Effect.catchCause(() =>
            Effect.logDebug("Could not answer ortresd", { tag: request.tag }),
          ),
        ),
      ),
    );
    return SLOTLESS_TAGS.has(request.tag) ? answer : slots.withPermits(1)(answer);
  };
  const subscription = ortresd["internal.vcs.nodeRequests"]().pipe(
    Stream.mapEffect(handle, { concurrency: "unbounded", unordered: true }),
    Stream.runDrain,
  );
  let failures = 0;
  while (true) {
    const started = yield* Clock.currentTimeMillis;
    const exit = yield* Effect.exit(subscription);
    const lasted = (yield* Clock.currentTimeMillis) - started;
    failures = lasted >= Duration.toMillis(HEALTHY_AFTER) ? 1 : failures + 1;
    if (Exit.isFailure(exit)) {
      yield* Effect.logDebug("ortresd's request stream failed", { failures });
    }
    yield* Effect.sleep(retryDelay(failures));
  }
});

const PullRequestStatusInput = Schema.Struct({
  cwd: Schema.String,
  details: OrtresdInternal.GitRemoteStatusDetails,
  refreshMissingPullRequest: Schema.optionalKey(Schema.Boolean),
});
const decodePullRequestStatus = Schema.decodeUnknownEffect(PullRequestStatusInput);
const encodeRemoteStatus = Schema.encodeEffect(Schema.NullOr(VcsStatusRemoteResult));
const decodeCwd = Schema.decodeUnknownEffect(Schema.Struct({ cwd: Schema.String }));
const decodeStatusPolicy = Schema.decodeUnknownEffect(
  Schema.Struct({ demandCwds: Schema.Array(Schema.String) }),
);
const decodeAutoPull = Schema.decodeUnknownEffect(
  Schema.Struct({
    cwd: Schema.String,
    branch: Schema.NullOr(Schema.String),
    policyCwds: Schema.Array(Schema.String),
  }),
);
const decodeWriteLease = Schema.decodeUnknownEffect(OrtresdWriteLeases.WriteLeaseInput);
const decodeLeaseId = Schema.decodeUnknownEffect(OrtresdWriteLeases.LeaseIdInput);
const decodeRelease = Schema.decodeUnknownEffect(OrtresdWriteLeases.ReleaseInput);

/**
 * What ortresd, which owns detailed git status, asks of this server: the pull
 * request lookup, the fetch, the fetch and background policies, cache
 * invalidation, the automatic pull (`VcsStatusBroadcaster.maybeAutoPull`), and
 * the write leases ortresd holds while it runs a write (OrtresdWriteLeases.ts).
 */
export const makeHandlers = Effect.gen(function* () {
  const git = yield* GitManager;
  const driver = yield* GitVcsDriver.GitVcsDriver;
  const workflow = yield* GitWorkflowService.GitWorkflowService;
  const backgroundPolicy = yield* BackgroundPolicy.BackgroundPolicy;
  const automaticFetchInterval = yield* VcsAutomaticFetchInterval;
  const autoPullPolicy = yield* VcsAutoPullPolicy;
  const registry = yield* VcsDriverRegistry.VcsDriverRegistry;
  const agentProfiles = yield* AgentProfiles.AgentProfileService;
  const keybindings = yield* Keybindings.Keybindings;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const path = yield* Path.Path;
  const writeLeases = yield* OrtresdWriteLeases.make({
    withFileLock: (files, effect) =>
      files === "library"
        ? libraryWritePermit.withPermits(1)(effect)
        : files === "agentProfiles"
          ? agentProfiles.withFolderLock(effect)
          : files === "keybindings"
            ? keybindings.withExternalWrite(effect)
            : serverSettings.withExternalWrite(effect),
    resolveRepository: (cwd) => registry.resolve({ cwd }).pipe(Effect.orDie, Effect.asVoid),
    withSharedConfigLock: (cwd, effect) => driver.withSharedConfigLock(cwd, effect),
    withCheckoutLease: (cwd, effect) => workflow.withCheckoutLease(cwd, effect).pipe(Effect.orDie),
    withWorkspaceLease: (cwd, effect) => withWorkspaceLease(path.resolve(cwd), effect),
    invalidateRefs: (cwd) => driver.invalidateRefs(cwd),
    claimStatusFetch: (cwd, remote, fetchedAll) =>
      driver.claimStatusFetch(cwd, remote, () => fetchedAll()).pipe(Effect.orDie),
  });
  return {
    pullRequestStatus: (payload) =>
      decodePullRequestStatus(payload).pipe(
        Effect.flatMap(({ cwd, details, refreshMissingPullRequest }) =>
          git.remoteStatus(
            { cwd },
            {
              refreshUpstream: false,
              statusDetails: details,
              ...(refreshMissingPullRequest ? { refreshMissingPullRequest } : {}),
            },
          ),
        ),
        Effect.flatMap(encodeRemoteStatus),
        Effect.orDie,
      ),
    fetchForStatus: (payload) =>
      decodeCwd(payload).pipe(
        Effect.flatMap(({ cwd }) => driver.readStatusRemoteHead(cwd, { refreshUpstream: true })),
        Effect.map((head) =>
          head === null
            ? null
            : {
                branchRef: head.branchRef,
                ...(head.upstreamRemoteName === undefined
                  ? {}
                  : { upstreamRemoteName: head.upstreamRemoteName }),
              },
        ),
        Effect.orDie,
      ),
    statusPolicy: Effect.fn("OrtresdNodeRequests.statusPolicy")(function* (payload: unknown) {
      const { demandCwds } = yield* decodeStatusPolicy(payload).pipe(Effect.orDie);
      const interval = yield* automaticFetchInterval;
      const shouldRun = (yield* Effect.forEach(
        demandCwds,
        (cwd) => backgroundPolicy.shouldRunScopeWork({ type: "vcs-status", cwd }),
        { concurrency: "unbounded" },
      )).some(Boolean);
      return { fetchIntervalMs: Duration.toMillis(interval), shouldRun };
    }),
    invalidateStatus: (payload) =>
      decodeCwd(payload).pipe(
        Effect.flatMap(({ cwd }) => git.invalidateStatus(cwd)),
        Effect.as(null),
        Effect.orDie,
      ),
    autoPull: (payload) =>
      decodeAutoPull(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ cwd, branch, policyCwds }) => {
          let attempted = false;
          return Effect.gen(function* () {
            const enabled = (yield* Effect.forEach(policyCwds, autoPullPolicy.isEnabled, {
              concurrency: "unbounded",
            })).some(Boolean);
            if (!enabled) return { attempted, pulled: false };
            yield* workflow.invalidateLocalStatus(cwd);
            const local = yield* workflow.localStatus({ cwd });
            if (
              !local.isRepo ||
              !local.isDefaultRef ||
              local.hasWorkingTreeChanges ||
              local.refName !== branch
            ) {
              return { attempted, pulled: false };
            }
            attempted = true;
            yield* workflow.pullCurrentBranch(cwd);
            yield* workflow.invalidateStatus(cwd);
            return { attempted, pulled: true };
          }).pipe(
            Effect.catch((error) =>
              Effect.logWarning("Automatic project pull failed", {
                cwdLength: cwd.length,
                errorTag: error._tag,
              }).pipe(Effect.as({ attempted, pulled: false })),
            ),
          );
        }),
      ),
    vcsWriteLease: (payload) =>
      decodeWriteLease(payload).pipe(Effect.orDie, Effect.flatMap(writeLeases.acquire)),
    vcsWriteLeaseRenew: (payload) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => writeLeases.renew(leaseId)),
      ),
    vcsWriteRelease: (payload) =>
      decodeRelease(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId, ...outcome }) => writeLeases.release(leaseId, outcome)),
      ),
  } satisfies NodeRequestHandlers;
});

export const layer = Layer.effectDiscard(
  Effect.all([
    makeHandlers,
    OrtresdWorktreePlans.makeHandlers,
    OrtresdCheckoutGuard.makeHandlers,
    OrtresdUsagePlan.makeHandlers,
    OrtresdWorkflowCheck.makeHandlers,
    OrtresdAcpRegistry.makeHandlers,
    OrtresdAcpManagement.makeHandlers,
    OrtresdClaudeInstances.makeHandlers,
    OrtresdCodexInstances.makeHandlers,
    OrtresdInstallation.makeHandlers,
    OrtresdProviderUpdate.makeHandlers,
    OrtresdResetCredits.makeHandlers,
    OrtresdGitHubAppTokens.makeHandlers,
    OrtresdProjectClones.makeHandlers,
    OrtresdPullRequests.makeHandlers,
    OrtresdReviewGuides.makeHandlers,
    OrtresdWorkspaceEntries.makeHandlers,
    OrtresdLocalEngines.makeHandlers,
    OrtresdInference.makeHandlers,
    OrtresdSecrets.makeHandlers,
    OrtresdUsageLimits.makeHandlers,
    OrtresdPortDiscovery.makeHandlers,
    OrtresdPreviews.makeHandlers,
    OrtresdDevices.makeHandlers,
    OrtresdDispatch.makeHandlers,
    OrtresdTerminals.makeHandlers,
    OrtresdStorageCleanup.makeHandlers,
    OrtresdScheduledTasks.makeHandlers,
    OrtresdWorkflows.makeHandlers,
    OrtresdDatabaseStorage.makeHandlers,
    OrtresdOrchestration.makeHandlers,
    OrtresdOrchestrationHost.makeHandlers,
    OrtresdBackgroundReads.makeHandlers,
    OrtresdHostFeeds.makeHandlers,
    OrtresdThreadAgents.makeHandlers,
    OrtresdThreadCleanup.makeHandlers,
    OrtresdThreadCredentials.makeHandlers,
    OrtresdMcpCallers.makeHandlers,
    OrtresdStackedActions.makeHandlers,
    OrtresdThreadTitles.makeHandlers,
    OrtresdProviderInstances.makeHandlers,
    OrtresdProviderRefresh.makeHandlers,
    OrtresdTriage.makeHandlers,
    OrtresdPeerLinks.makeHandlers,
    OrtresdSourceControlDiscovery.makeHandlers,
    OrtresdSelfUpdate.makeHandlers,
    OrtresdServerConfig.make.pipe(Effect.map((config) => config.handlers)),
  ]).pipe(
    Effect.flatMap((groups) =>
      Effect.forkScoped(serve(Object.assign({}, ...groups) as NodeRequestHandlers)),
    ),
  ),
);

/** `layer` when ortresd started this server; nothing otherwise. */
export const layerFromEnvironment = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.empty,
      onSome: () => layer.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);
