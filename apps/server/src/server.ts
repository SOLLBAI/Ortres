import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import type { RelayManagedEndpointRuntimeConfig } from "@ortres/contracts/relay";
import * as Random from "effect/Random";
import * as EnvironmentKeys from "./cloud/environmentKeys.ts";
import * as AssetSigner from "./assets/AssetSigner.ts";
import * as WorkspacePreviewRevisions from "./assets/WorkspacePreviewRevisions.ts";
import * as DatabaseStorage from "./persistence/DatabaseStorage.ts";
import * as StorageCleanup from "./storageCleanup.ts";
import * as MilestoneHub from "./milestones/MilestoneHub.ts";
import * as OrchestrationMilestones from "./milestones/OrchestrationMilestones.ts";
// Effect wraps this raw Node HTTP server after its startup and write-error guards attach.
// @effect-diagnostics nodeBuiltinImport:off
import * as NodeHttp from "node:http";

import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { EnvironmentHttpApi, type RepositoryIdentity } from "@ortres/contracts";
import * as FeatureFlags from "@ortres/shared/FeatureFlags";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { FetchHttpClient, HttpRouter, HttpServer } from "effect/http";
import * as HttpApiBuilder from "effect/http-api/HttpApiBuilder";

import * as HostPowerMonitor from "./background/HostPowerMonitor.ts";
import * as KeepAwake from "./background/KeepAwake.ts";
import * as ServerConfig from "./config.ts";
import * as ServerHttp from "./http.ts";
import {
  guardHttpResponseWriteErrors,
  keepIdleConnections,
  rejectRequestsUntilServing,
} from "./httpResponseErrorGuard.ts";
import { resolveLauncherPath } from "./cloud/pinnedRuntime.ts";
import { fixPath, refreshPathFromLoginShell } from "./os-jank.ts";
import * as Ws from "./ws.ts";
import * as AgentScopeLive from "./process/agentScope.ts";
import * as ExternalLauncher from "./process/externalLauncher.ts";
import * as ProcessLauncher from "./process/ProcessLauncher.ts";
import * as SpawnWorker from "./process/SpawnWorker.ts";
import * as NodePtyAdapter from "./terminal/NodePtyAdapter.ts";
import * as PullRequestHttp from "./pullRequest/http.ts";
import * as SpeechModelStore from "./speech/SpeechModelStore.ts";
import * as SpeechService from "./speech/SpeechService.ts";
import * as CloudSpeech from "./speech/CloudSpeech.ts";
import { speechHttpApiLayer } from "./speech/http.ts";
import { speechStreamRouteLayer } from "./speech/stream.ts";
import * as PullRequestProviderRegistry from "./pullRequest/PullRequestProviderRegistry.ts";
import * as PullRequestService from "./pullRequest/PullRequestService.ts";
import * as IssueService from "./issue/IssueService.ts";
import * as IssueTrackerConnections from "./issue/IssueTrackerConnections.ts";
import * as IssueTrackerBindings from "./persistence/IssueTrackerBindings.ts";
import * as IssueTrackerRegistry from "./issue/IssueTrackerRegistry.ts";
import * as SqlitePersistence from "./persistence/Sqlite.ts";
import { BUILD_MIGRATION_HEAD } from "./persistence/databaseMigrationHead.ts";
import { resolveSpawnCommand } from "@ortres/shared/shell";
import * as PullRequestFilesViewed from "./persistence/PullRequestFilesViewed.ts";
import * as PullRequestReviewGuides from "./persistence/PullRequestReviewGuides.ts";
import * as ServerLifecycleEvents from "./serverLifecycleEvents.ts";
import * as ModelManifest from "./provider/ModelManifest.ts";
import * as ResetCreditCoordinator from "./provider/resetCreditCoordinator.ts";
import * as EventNdjsonLogger from "./provider/EventNdjsonLogger.ts";
import * as ProviderLatestVersions from "@ortres/provider-core/server/ProviderLatestVersions";
import * as OpenCodeRuntime from "@ortres/provider-opencode/server/OpenCodeRuntime";
import * as OpenCodeServerLedger from "@ortres/provider-opencode/server/OpenCodeServerLedger";
import * as ProviderHostLive from "./provider/ProviderHostLive.ts";
import * as ProviderMaintenanceRunner from "./provider/providerMaintenanceRunner.ts";
import * as DocumentText from "./provider/DocumentText.ts";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import * as CheckpointDiffQuery from "./checkpointing/CheckpointDiffQuery.ts";
import * as NativeChildWorkQuery from "./orchestration-v2/NativeChildWorkQuery.ts";
import * as CheckpointStore from "./checkpointing/CheckpointStore.ts";
import * as SourceControlBuiltInDrivers from "./sourceControl/builtInDrivers.ts";
import * as SourceControlSignIn from "./sourceControl/SourceControlSignIn.ts";
import { BUILT_IN_SOURCE_CONTROL_DRIVER_LIST } from "./sourceControl/sourceControlDefinitions.ts";
import * as TextGeneration from "./textGeneration/TextGeneration.ts";
import * as SecretCheck from "./secrets/SecretCheck.ts";
import * as SecretResolver from "./secrets/SecretResolver.ts";
import * as ProviderInstanceRegistryHydration from "./provider/ProviderInstanceRegistryHydration.ts";
import * as ProviderHostPathWatcher from "./provider/ProviderHostPathWatcher.ts";
import * as ProjectSettingsOverrideSweep from "./provider/ProjectSettingsOverrideSweep.ts";
import * as McpHttpServer from "./mcp/McpHttpServer.ts";
import * as PeerForwarding from "./peer/PeerForwarding.ts";
import * as RemoteDelegation from "./peer/RemoteDelegation.ts";
import * as PeerClientPairing from "./peer/PeerClientPairing.ts";
import * as PeerClientPairingHttp from "./peer/http.ts";
import * as PeerMcpClient from "./peer/PeerMcpClient.ts";
import * as PeerThreadRelay from "./peer/PeerThreadRelay.ts";
import * as McpSessionRegistry from "./mcp/McpSessionRegistry.ts";
import * as DeviceHubProxy from "./device/DeviceHubProxy.ts";
import * as PreviewTunnel from "./preview/PreviewTunnel.ts";
import * as M3PluginHost from "./m3PluginRoute.ts";
import * as ServerBrowser from "./preview/ServerBrowser.ts";
import * as PreviewAgentActivity from "./preview/PreviewAgentActivity.ts";
import * as DesktopBrowserChannel from "./preview/DesktopBrowserChannel.ts";
import * as ServerBrowserStream from "./preview/ServerBrowserStream.ts";
import * as PreviewBrowser from "./preview/PreviewBrowser.ts";
import * as ProcessRunner from "./processRunner.ts";
import * as GitManager from "./git/GitManager.ts";
import * as EnvironmentTheme from "./environmentTheme.ts";
import * as AgentProfiles from "./agentProfiles/AgentProfileService.ts";
import * as Keybindings from "./keybindings.ts";
import * as ServerRuntimeStartup from "./serverRuntimeStartup.ts";
import * as ServerOwnership from "./serverOwnership.ts";
import * as AgentAwarenessRelay from "./relay/AgentAwarenessRelay.ts";
import { hasCloudPublicConfig } from "./cloud/publicConfig.ts";
import * as ServerSettings from "./serverSettings.ts";
import * as ManagedLimits from "./policy/managedLimits.ts";
import * as ManagedPolicy from "./policy/ManagedPolicy.ts";
import * as ProjectEnrichmentService from "./project/ProjectEnrichmentService.ts";
import * as NativeAppIconResolver from "./assets/NativeAppIconResolver.ts";
import * as AntigravityInstallation from "./provider/AntigravityInstallation.ts";
import * as ProviderInstallation from "./provider/providerInstallation.ts";
import * as CodexInstallation from "./provider/CodexInstallation.ts";
import * as ProviderInstallationGate from "./provider/ProviderInstallationGate.ts";
import * as AgentAssetsScanner from "./agentAssets/AgentAssetsScanner.ts";
import * as MarketplaceManager from "./marketplace/MarketplaceManager.ts";
import * as HarnessDiscovery from "./provider/HarnessDiscovery.ts";
import * as ProviderInstanceRegistry from "./provider/ProviderInstanceRegistry.ts";
import * as ProviderAdapterRegistry from "./orchestration-v2/ProviderAdapterRegistry.ts";
import * as ProviderRegistry from "./provider/ProviderRegistry.ts";
import * as ProviderUsageLimitsIngestion from "./provider/ProviderUsageLimitsIngestion.ts";
import * as UsageLimitSources from "./usage/UsageLimitSources.ts";
import * as InferenceGateway from "./inference/InferenceGateway.ts";
import * as InferenceRouting from "./inference/InferenceRouting.ts";
import * as InferenceGatewayAccess from "./inference/InferenceGatewayAccess.ts";
import * as InferenceDiscovery from "./inference/InferenceDiscovery.ts";
import * as InferenceStops from "./inference/InferenceStops.ts";
import * as InferenceRequests from "./persistence/InferenceRequests.ts";
import * as ProjectFaviconResolver from "./project/ProjectFaviconResolver.ts";
import * as T3ProjectFileLoader from "./project/T3ProjectFileLoader.ts";
import * as RepositoryIdentityResolver from "./project/RepositoryIdentityResolver.ts";
import * as WorkspaceEntries from "./workspace/WorkspaceEntries.ts";
import * as WorkspaceFolders from "./workspace/WorkspaceFolders.ts";
import * as LayoutCommandApprovals from "./workspace/LayoutCommandApprovals.ts";
import * as LayoutCommandApprovalWrites from "./workspace/LayoutCommandApprovalWrites.ts";
import * as TaskFolders from "./workspace/TaskFolders.ts";
import * as KnownWorkspaces from "./workspace/KnownWorkspaces.ts";
import * as WorkspaceFileSystem from "./workspace/WorkspaceFileSystem.ts";
import * as WorkspacePaths from "./workspace/WorkspacePaths.ts";
import * as GitVcsDriver from "./vcs/GitVcsDriver.ts";
import * as VcsAutomaticFetchInterval from "./vcs/VcsAutomaticFetchInterval.ts";
import * as VcsDriverRegistry from "./vcs/VcsDriverRegistry.ts";
import * as VcsProjectConfig from "./vcs/VcsProjectConfig.ts";
import * as VcsProcess from "./vcs/VcsProcess.ts";
import * as VcsProvisioningService from "./vcs/VcsProvisioningService.ts";
import * as VcsStatusBroadcaster from "./vcs/VcsStatusBroadcaster.ts";
import * as OrtresdAcpManagement from "./ortresd/OrtresdAcpManagement.ts";
import * as OrtresdAcpRegistry from "./ortresd/OrtresdAcpRegistry.ts";
import * as OrtresdAuth from "./ortresd/OrtresdAuth.ts";
import * as OrtresdBackgroundPolicy from "./ortresd/OrtresdBackgroundPolicy.ts";
import * as OrtresdCheckoutGuard from "./ortresd/OrtresdCheckoutGuard.ts";
import * as OrtresdDatabaseStorage from "./ortresd/OrtresdDatabaseStorage.ts";
import * as OrtresdConnect from "./ortresd/OrtresdConnect.ts";
import * as OrtresdDevices from "./ortresd/OrtresdDevices.ts";
import * as OrtresdDispatch from "./ortresd/OrtresdDispatch.ts";
import * as OrtresdServerConfig from "./ortresd/OrtresdServerConfig.ts";
import * as OrtresdClaudeInstances from "./ortresd/OrtresdClaudeInstances.ts";
import * as OrtresdCodexInstances from "./ortresd/OrtresdCodexInstances.ts";
import * as OrtresdInstallation from "./ortresd/OrtresdInstallation.ts";
import * as OrtresdProviderUpdate from "./ortresd/OrtresdProviderUpdate.ts";
import * as OrtresdResetCredits from "./ortresd/OrtresdResetCredits.ts";
import * as OrtresdInference from "./ortresd/OrtresdInference.ts";
import * as OrtresdLocalEngines from "./ortresd/OrtresdLocalEngines.ts";
import * as OrtresdMcpSessions from "./ortresd/OrtresdMcpSessions.ts";
import * as OrtresdInternal from "./ortresd/OrtresdInternal.ts";
import * as OrtresdInstallOwner from "./ortresd/OrtresdInstallOwner.ts";
import * as OrtresdMcpCallers from "./ortresd/OrtresdMcpCallers.ts";
import * as OrtresdOrchestration from "./ortresd/OrtresdOrchestration.ts";
import * as OrtresdPortDiscovery from "./ortresd/OrtresdPortDiscovery.ts";
import * as OrtresdPeerLinks from "./ortresd/OrtresdPeerLinks.ts";
import * as OrtresdProjectClones from "./ortresd/OrtresdProjectClones.ts";
import * as OrtresdProviderAuth from "./ortresd/OrtresdProviderAuth.ts";
import * as OrtresdResourceMonitor from "./ortresd/OrtresdResourceMonitor.ts";
import * as OrtresdUsagePlan from "./ortresd/OrtresdUsagePlan.ts";
import * as OrtresdWorkflowCheck from "./ortresd/OrtresdWorkflowCheck.ts";
import * as OrtresdNodeRequests from "./ortresd/OrtresdNodeRequests.ts";
import * as OrtresdReviewGuides from "./ortresd/OrtresdReviewGuides.ts";
import * as OrtresdTables from "./ortresd/OrtresdTables.ts";
import * as OrtresdSecrets from "./ortresd/OrtresdSecrets.ts";
import * as OrtresdStorageCleanup from "./ortresd/OrtresdStorageCleanup.ts";
import * as OrtresdPreviews from "./ortresd/OrtresdPreviews.ts";
import * as OrtresdProviderInstances from "./ortresd/OrtresdProviderInstances.ts";
import * as OrtresdProviderRefresh from "./ortresd/OrtresdProviderRefresh.ts";
import * as OrtresdTerminals from "./ortresd/OrtresdTerminals.ts";
import * as OrtresdThreadCleanup from "./ortresd/OrtresdThreadCleanup.ts";
import * as OrtresdThreadCredentials from "./ortresd/OrtresdThreadCredentials.ts";
import * as OrtresdSignIn from "./ortresd/OrtresdSignIn.ts";
import * as OrtresdThreadAgents from "./ortresd/OrtresdThreadAgents.ts";
import * as OrtresdThreadTitles from "./ortresd/OrtresdThreadTitles.ts";
import * as OrtresdTriage from "./ortresd/OrtresdTriage.ts";
import * as OrtresdUsageLimits from "./ortresd/OrtresdUsageLimits.ts";
import * as GitWorkflowService from "./git/GitWorkflowService.ts";
import * as ReviewService from "./review/ReviewService.ts";
import * as SourceControlProviderRegistry from "./sourceControl/SourceControlProviderRegistry.ts";
import * as PullRequestReadCache from "./pullRequest/PullRequestReadCache.ts";
import * as SourceControlRateLimit from "@ortres/source-control-core/server/SourceControlRateLimit";
import * as SourceControlRepositoryService from "./sourceControl/SourceControlRepositoryService.ts";
import * as HeapSnapshot from "./observability/HeapSnapshot.ts";
import * as HeapTrim from "./observability/HeapTrim.ts";
import * as EventLoopMonitor from "./observability/EventLoopMonitor.ts";
import * as ServerEnvironment from "./environment/ServerEnvironment.ts";
import * as DirectEndpoints from "./environment/DirectEndpoints.ts";
import * as RemoteOpenTargets from "./environment/RemoteOpenTargets.ts";
import * as AuthHttp from "./auth/http.ts";
import * as ReplayMarkers from "./auth/replayMarkers.ts";
import * as ServerSecretStore from "./auth/ServerSecretStore.ts";
import * as ServerE2eeIdentity from "./auth/ServerE2eeIdentity.ts";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as CodexManagedTokenBroker from "./provider/CodexManagedTokenBroker.ts";
import * as WebhookRoute from "./scheduledTasks/webhookRoute.ts";
import * as RelayDeliveryProof from "./scheduledTasks/RelayDeliveryProof.ts";
import * as HeldHooksWaker from "./relay/HeldHooksWaker.ts";
import * as McpOAuth from "./auth/McpOAuth.ts";
import * as McpOAuthHttp from "./auth/mcpOAuthHttp.ts";
import {
  relayHookBaseUrl,
  ScheduledTaskWebhookOrigin,
} from "./scheduledTasks/ScheduledTaskService.ts";
import {
  CLOUD_ENDPOINT_RUNTIME_CONFIG,
  decodeRuntimeConfig,
  RELAY_URL_SECRET,
} from "./cloud/config.ts";
import * as AuthOwner from "./auth/AuthOwner.ts";
import * as EnvironmentAuth from "./auth/EnvironmentAuth.ts";
import * as EnvironmentAuthPolicy from "./auth/EnvironmentAuthPolicy.ts";
import {
  createMtlsHttpsServer,
  isMtlsEnabled,
  resolveMtlsServerConfig,
} from "./auth/MtlsServer.ts";
import * as CloudHttp from "./cloud/http.ts";
import * as GuestHttp from "./guest/http.ts";
import * as LinkThreadHttp from "./peer/linkThreadHttp.ts";
import * as CloudLink from "./cloud/CloudLink.ts";
import * as ConnectReachability from "./cloud/ConnectReachability.ts";
import { pendingServiceUpdateExists } from "./cloud/updateHandoff.ts";
import * as CloudManagedEndpointRuntime from "./cloud/ManagedEndpointRuntime.ts";
import * as RelayClientLedger from "./cloud/RelayClientLedger.ts";
import {
  MANAGED_TUNNEL_FIRST_REGISTRATION_JITTER,
  makeManagedTunnelRecovery,
  managedTunnelStartupAction,
  retryDesiredLinkReconcile,
  retryManagedTunnelRegistration,
  watchManagedTunnelOrigin,
} from "./cloud/managedTunnelStartup.ts";
import * as CloudCliTokenManager from "./cloud/CliTokenManager.ts";
import * as CloudCliState from "./cloud/CliState.ts";
import * as ServerSelfUpdate from "./cloud/selfUpdate.ts";
import * as DesktopAppUpdate from "./desktopUpdate/DesktopAppUpdate.ts";
import * as ServiceLauncherClient from "./cloud/serviceLauncherClient.ts";
import * as ProcessDiagnostics from "./diagnostics/ProcessDiagnostics.ts";
import * as HostResources from "./resourceMonitor/HostResources.ts";
import * as ProcessResourceMonitor from "./diagnostics/ProcessResourceMonitor.ts";
import * as TriageService from "./triage/TriageService.ts";
import * as DesktopHostChannel from "./resourceMonitor/DesktopHostChannel.ts";
import * as ResourceAttribution from "./resourceMonitor/ResourceAttribution.ts";
import * as ResourceMonitorBinary from "./resourceMonitor/ResourceMonitorBinary.ts";
import * as AntigravityUsage from "./provider/Drivers/AntigravityUsage.ts";
import { MuseUsageHome } from "@ortres/provider-muse/server";
import * as CursorAccountReader from "@ortres/provider-cursor/server/CursorAccountReader";
import * as CursorUsageAccounts from "@ortres/provider-cursor/server/CursorUsageAccounts";
import * as UsageService from "./usage/UsageService.ts";
import * as CodexUsageHistory from "./usage/CodexUsageHistory.ts";
import * as ResourceCleanupService from "./orchestration-v2/ResourceCleanupService.ts";
import * as RuntimeLayer from "./orchestration-v2/runtimeLayer.ts";
import * as ThreadReactors from "./orchestration-v2/threadReactors.ts";
import * as ThreadViewers from "./orchestration-v2/ThreadViewers.ts";
import * as WorkflowForge from "./workflows/WorkflowForge.ts";
import * as ProjectStore from "./orchestration-v2/ProjectStore.ts";
import * as ThreadSearch from "./orchestration-v2/ThreadSearch.ts";
import * as ThreadPullRequestService from "./orchestration-v2/ThreadPullRequestService.ts";
import * as ThreadIssueService from "./orchestration-v2/ThreadIssueService.ts";
import * as RunFinalizationService from "./orchestration-v2/RunFinalizationService.ts";
import * as ProjectionMaintenance from "./orchestration-v2/ProjectionMaintenance.ts";
import * as ProjectionStoreV2 from "./orchestration-v2/ProjectionStore.ts";
import { makePersistedServerRuntimeState } from "./serverRuntimeState.ts";
import { closeNonPrivateNetworkConnections, localListener } from "./startupAccess.ts";
import { requireSidecar, SidecarConfig, SidecarHost } from "./sidecar.ts";
import * as OrchestrationHttp from "./orchestration-v2/http.ts";
import * as ProjectHttp from "./project/http.ts";
import * as NetService from "@ortres/shared/Net";
import * as RelayClient from "@ortres/shared/relayClient";
import {
  disableTailscaleServe,
  ensureTailscaleServe,
  readTailscaleServeRootHolder,
  readTailscaleServeRoutesTo,
  readTailscaleStatus,
} from "@ortres/tailscale";
import * as ServerActivation from "./serverActivation.ts";

// Escaped MCP handoff provenance can exceed find-my-way's 100-character segment default.
const HTTP_ROUTER_CONFIG = {
  maxParamLength: 512,
} as const;

// Skip Effect's default 20 s grace; WebSocket scope finalizers already close connections gracefully.
const HTTP_PREEMPTIVE_SHUTDOWN_GRACE_MS = 0;
const layerResourceAttribution = ResourceAttribution.layer;
const layerApplicationObservability = EventLoopMonitor.layer.pipe(
  Layer.provideMerge(layerResourceAttribution),
);

// Share rotation state so driver loggers cannot race.
const layerProviderEventLoggers = Layer.effect(
  ProviderEventLoggers.ProviderEventLoggers,
  Effect.gen(function* () {
    const { providerEventLogPath } = yield* ServerConfig.ServerConfig;
    const attribution = yield* ResourceAttribution.ResourceAttribution;
    const store = yield* EventNdjsonLogger.makeEventNdjsonLogStore(providerEventLogPath, {
      attribution,
    }).pipe(
      Effect.catch((error) =>
        Effect.logWarning(error.message, { error }).pipe(
          Effect.annotateLogs({ scope: "provider-observability" }),
          Effect.as(undefined),
        ),
      ),
    );
    if (!store) return ProviderEventLoggers.NoOpProviderEventLoggers;
    yield* Effect.addFinalizer(() => store.close());
    return { native: store.logger("native"), canonical: store.logger("canonical") };
  }),
);

const layerPtyAdapter = NodePtyAdapter.layer;

const layerServerSettings = ServerSettings.layer.pipe(
  Layer.provide(ServerSecretStore.layer),
  Layer.provideMerge(ManagedPolicy.layer),
  Layer.provideMerge(SqlitePersistence.layerConfig),
);

const layerDesktopHostChannel = DesktopHostChannel.layer.pipe(
  Layer.provideMerge(layerServerSettings),
);

const layerResourceMonitor = OrtresdResourceMonitor.layer.pipe(
  Layer.provide(ResourceMonitorBinary.layer),
  Layer.provideMerge(layerDesktopHostChannel),
);

const layerHostPowerMonitor = HostPowerMonitor.layer.pipe(Layer.provide(layerDesktopHostChannel));

// A fresh receiver layer would open a second reader on the desktop host channel fd.
const layerDesktopAppUpdate = DesktopAppUpdate.layer.pipe(Layer.provide(layerDesktopHostChannel));

const layerBackground = OrtresdBackgroundPolicy.layer.pipe(
  Layer.provide(layerHostPowerMonitor),
  Layer.provideMerge(layerServerSettings),
);

const layerUsage = UsageService.layer.pipe(
  Layer.provide(
    Layer.mergeAll(
      AntigravityUsage.layer,
      MuseUsageHome.layer,
      CodexUsageHistory.layer,
      CursorUsageAccounts.layer.pipe(Layer.provide(CursorAccountReader.layer)),
    ).pipe(Layer.provide(ProviderHostLive.layer.pipe(Layer.provide(ServerSecretStore.layer)))),
  ),
  Layer.provide(layerServerSettings),
);

const layerResourceDiagnostics = Layer.mergeAll(
  HostResources.layer,
  layerResourceMonitor,
  ProcessDiagnostics.layer.pipe(Layer.provide(layerResourceMonitor)),
  ProcessResourceMonitor.layer.pipe(Layer.provide(layerResourceMonitor)),
);

const layerRelayClient = Layer.unwrap(
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    const policy = yield* ManagedPolicy.ManagedPolicy;
    const layerCloudflared = RelayClient.layerCloudflared({ baseDir: config.baseDir });
    if (ManagedLimits.allowsConnect(policy)) return layerCloudflared;
    // The connector only carries Ortres Connect, so a policy without Connect never installs one.
    const refused = Effect.fn("RelayClient.installRefusedByPolicy")(function* () {
      return yield* new RelayClient.RelayClientInstallError({
        reason: "managed_by_policy",
        message: ManagedLimits.refuseConnect(policy).message,
      });
    });
    return Layer.effect(
      RelayClient.RelayClient,
      Effect.gen(function* () {
        const relayClient = yield* RelayClient.RelayClient;
        return RelayClient.RelayClient.of({
          ...relayClient,
          install: refused(),
          installWithProgress: refused,
        });
      }),
    ).pipe(Layer.provide(layerCloudflared));
  }),
).pipe(Layer.provide(ManagedPolicy.layer));

// NodeServices and NodeHttpServer each output Node's own spawner, so each is followed by this one.
const layerSpawner = SpawnWorker.layerServer.pipe(Layer.provide(NodeServices.layer));

const layerHttpServer = Layer.unwrap(
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    // Before binding: a host the policy does not allow must never listen, not even briefly.
    const policy = yield* ManagedPolicy.ManagedPolicy;
    const bindHost = yield* ManagedLimits.checkServerReachability(policy, {
      authPolicy: EnvironmentAuthPolicy.resolveServerAuthPolicy(config),
      host: config.host,
      tailscaleServeEnabled: config.tailscaleServeEnabled,
      privateNetworkOnly: config.privateNetworkOnly,
    });
    yield* ManagedLimits.closeTailscaleServeTo(policy, { host: bindHost, port: config.port });
    const runSync = Effect.runSyncWith(yield* Effect.context<never>());
    const sidecar = yield* SidecarConfig;
    // Behind ortresd, which owns the public listener and its network filter.
    const listen = Option.match(sidecar.port, {
      onNone: () => ({ host: bindHost, port: config.port }),
      onSome: (port) => ({ host: "127.0.0.1", port }),
    });
    const mtlsResolved = isMtlsEnabled(config)
      ? yield* resolveMtlsServerConfig({
          enabled: true,
          mtlsDir: config.mtlsDir,
          host: bindHost,
          certPath: config.tlsCertPath,
          keyPath: config.tlsKeyPath,
          caPath: config.tlsCaPath,
        })
      : undefined;
    if (Option.isSome(sidecar.port)) {
      const marketplace = MarketplaceManager.sidecarMarketplace({
        dataDirectory: config.baseDir,
        libraryDirectory: config.libraryDir,
      });
      // ortresd binds the public listener this config resolved to; see sidecar.ts.
      yield* (yield* SidecarHost).listening({
        host: bindHost ?? null,
        port: config.port,
        privateNetworkOnly: config.privateNetworkOnly === true,
        mtls: mtlsResolved !== undefined,
        tls: {
          certPath: config.tlsCertPath ?? null,
          keyPath: config.tlsKeyPath ?? null,
          caPath: config.tlsCaPath ?? null,
        },
        homeDir: yield* HostProcess.HomeDirectory,
        stateDir: config.stateDir,
        secretsDir: config.secretsDir,
        mtlsDir: config.mtlsDir,
        dbPath: config.dbPath,
        migrationHead: BUILD_MIGRATION_HEAD,
        gitCommand: yield* resolveSpawnCommand("git", []).pipe(
          Effect.map((git) => (git.shell ? null : git.command)),
        ),
        collationLocale: new Intl.Collator().resolvedOptions().locale,
        managedPolicy: policy.summary !== undefined,
        marketplaceLibraryDir: marketplace.libraryDir,
        marketplaceCatalog: marketplace.catalog,
        cwd: config.cwd,
        serverSelfUpdate: ServerSelfUpdate.resolveServerSelfUpdateCapability({
          desktopManaged: config.mode === "desktop",
          launcherManaged: (yield* ServiceLauncherClient.resolveServiceLauncherMode()).managed,
        }),
        serverFacts: yield* OrtresdServerConfig.serverFacts,
      });
    }
    if (mtlsResolved !== undefined) {
      yield* Effect.logInfo("Starting local TLS 1.3 mTLS server", {
        caFingerprint256: mtlsResolved.caFingerprint256,
        serverFingerprint256: mtlsResolved.serverFingerprint256,
        managedPki: mtlsResolved.isManagedPki,
      });
    }
    return NodeHttpServer.layer(
      () => {
        const rawServer =
          mtlsResolved === undefined
            ? NodeHttp.createServer()
            : Option.isSome(sidecar.port)
              ? requireSidecar(NodeHttp.createServer(), sidecar.secret)
              : createMtlsHttpsServer(mtlsResolved, {
                  onRevokedClient: (peer) => {
                    runSync(
                      Effect.logWarning("Rejected revoked mTLS client certificate", {
                        serialNumber: peer.serialNumber,
                        fingerprint256: peer.fingerprint256,
                      }),
                    );
                  },
                });
        const server = rejectRequestsUntilServing(
          keepIdleConnections(guardHttpResponseWriteErrors(rawServer)),
        );
        if (config.privateNetworkOnly && Option.isNone(sidecar.port)) {
          runSync(closeNonPrivateNetworkConnections(server));
        }
        return server;
      },
      {
        host: listen.host,
        port: listen.port,
        gracefulShutdownTimeout: HTTP_PREEMPTIVE_SHUTDOWN_GRACE_MS,
        // Context takeover stays enabled (ws default) so the compression
        // window is shared across frames â€” that also makes small frames cheap
        // to compress, so no size threshold is set (ws only honors
        // `threshold` when context takeover is disabled).
        websocket: { perMessageDeflate: true },
      },
    ).pipe(Layer.merge(layerSpawner));
  }),
).pipe(
  Layer.provide(ManagedPolicy.layer),
  // NodeHttpServer.layer also outputs NodeServices, whose spawner would shadow the wrapped one.
  (layer) => ProcessLauncher.layerServer.pipe(Layer.provideMerge(layer)),
);

const layerPlatformServices = DocumentText.layer.pipe(
  Layer.provideMerge(ProcessLauncher.layerServer),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer, layerSpawner)),
);

// Settles who owns the threads and sign-in after the migrations and before anything else can use
// the database.
const layerPersistence = OrtresdAuth.layerOwner(
  layerServerSettings,
  OrtresdInternal.layerFromConfig,
).pipe(
  Layer.provideMerge(OrtresdOrchestration.layerOwner(layerServerSettings)),
  Layer.provideMerge(SqlitePersistence.layerConfig),
);

const layerVcsDriverRegistry = VcsDriverRegistry.layer.pipe(Layer.provide(VcsProjectConfig.layer));

const layerSourceControlProviderRegistry = SourceControlProviderRegistry.layer.pipe(
  Layer.provideMerge(SourceControlBuiltInDrivers.layer),
  Layer.provideMerge(GitVcsDriver.layer),
  Layer.provideMerge(layerVcsDriverRegistry),
);

const layerRepositoryIdentityResolver = Layer.effect(
  RepositoryIdentityResolver.RepositoryIdentityResolver,
  Effect.gen(function* () {
    const registry = yield* SourceControlProviderRegistry.SourceControlProviderRegistry;
    return yield* RepositoryIdentityResolver.make({
      refine: Effect.fn(function* (identity: RepositoryIdentity) {
        for (const { kind } of BUILT_IN_SOURCE_CONTROL_DRIVER_LIST) {
          const provider = yield* registry.get(kind);
          if (provider.refineRepositoryIdentity === undefined) continue;
          const refined = yield* provider.refineRepositoryIdentity({
            identity,
            resolveContext: (input) =>
              registry.resolveHandle(input).pipe(Effect.map((handle) => handle.context)),
          });
          if (refined !== identity) return refined;
        }
        return identity;
      }),
    });
  }),
).pipe(Layer.provide(layerSourceControlProviderRegistry), Layer.provide(ProcessRunner.layer));

const layerPullRequestService = PullRequestService.layer.pipe(
  Layer.provide(PullRequestProviderRegistry.layer),
  Layer.provide(PullRequestFilesViewed.layer),
  Layer.provide(PullRequestReadCache.layer),
  Layer.provide(layerSourceControlProviderRegistry),
  Layer.provide(SourceControlRateLimit.layer),
);

// Both read the one registry, so a standalone tracker connected in Settings is the same
// instance the listing reads through.
const layerIssueService = Layer.merge(IssueService.layer, IssueTrackerConnections.layer).pipe(
  Layer.provide(Layer.merge(IssueTrackerRegistry.layer, IssueTrackerBindings.layer)),
);

// One instance serves MCP link calls and refreshes snapshots on thread events.
const layerThreadIssueService = ThreadIssueService.layer;

const layerGitManager = GitManager.layer.pipe(
  Layer.provide(Layer.merge(ProjectionStoreV2.layer, ProjectStore.layer)),
  Layer.provide(layerPullRequestService.pipe(Layer.provide(RuntimeLayer.layerProjectService))),
  Layer.provideMerge(RuntimeLayer.layerProjectSetupScriptRunner),
  Layer.provideMerge(RuntimeLayer.layerWorktreeSetupTracker),
  // Remote status reads go through ortresd when it started this server.
  Layer.provideMerge(GitVcsDriver.layerFromEnvironment),
  Layer.provideMerge(layerSourceControlProviderRegistry),
  Layer.provideMerge(TextGeneration.layer.pipe(Layer.provide(layerSourceControlProviderRegistry))),
);

const layerGit = Layer.empty.pipe(
  Layer.provideMerge(layerGitManager),
  Layer.provideMerge(GitVcsDriver.layerFromEnvironment),
);

const layerGitWorkflow = GitWorkflowService.layer.pipe(
  Layer.provideMerge(layerVcsDriverRegistry),
  Layer.provideMerge(layerGit),
);

const layerSourceControlRepositoryService = SourceControlRepositoryService.layer.pipe(
  Layer.provideMerge(GitVcsDriver.layer),
  Layer.provideMerge(layerSourceControlProviderRegistry),
);

const layerProjectCloneTracker = OrtresdProjectClones.layerTracker.pipe(
  Layer.provide(layerSourceControlRepositoryService),
);

const layerKnownWorkspaces = KnownWorkspaces.layer.pipe(
  Layer.provide(ProjectStore.layer),
  Layer.provide(GitVcsDriver.layer),
);

const layerReview = ReviewService.layer.pipe(
  Layer.provideMerge(layerKnownWorkspaces),
  Layer.provideMerge(GitVcsDriver.layer),
  Layer.provideMerge(layerVcsDriverRegistry),
);

const layerTaskFolders = TaskFolders.layer.pipe(
  Layer.provide(
    Layer.mergeAll(
      OrtresdTables.layerTaskFolderStore,
      LayoutCommandApprovals.layer,
      ManagedPolicy.layer,
      ProjectStore.layer,
      ProjectionStoreV2.layer,
      VcsProcess.layer,
    ),
  ),
  Layer.provide(layerGitWorkflow),
);

const layerWorkspaceEntries = WorkspaceEntries.layer.pipe(Layer.provide(WorkspacePaths.layer));

const layerVcs = Layer.empty.pipe(
  Layer.provideMerge(VcsProjectConfig.layer),
  Layer.provideMerge(layerVcsDriverRegistry),
  Layer.provideMerge(VcsProvisioningService.layer.pipe(Layer.provide(layerVcsDriverRegistry))),
  Layer.provideMerge(layerGitWorkflow),
  Layer.provideMerge(layerReview),
  Layer.provideMerge(layerSourceControlRepositoryService),
  Layer.provideMerge(
    SourceControlSignIn.layer.pipe(Layer.provide(layerSourceControlProviderRegistry)),
  ),
  Layer.provideMerge(layerProjectCloneTracker),
  // Answers what ortresd asks of this server, when ortresd started it.
  Layer.provideMerge(
    OrtresdNodeRequests.layerFromEnvironment.pipe(
      Layer.provide(layerGitWorkflow),
      Layer.provide(layerPullRequestService.pipe(Layer.provide(RuntimeLayer.layerProjectService))),
      // The same instances the runtime uses: layers memoize by reference.
      Layer.provide(
        Layer.mergeAll(
          layerTaskFolders,
          layerWorkspaceEntries,
          AgentProfiles.layer,
          Keybindings.layer,
          layerServerSettings,
          layerDesktopHostChannel,
          ServiceLauncherClient.layer,
        ),
      ),
      Layer.provide(
        VcsStatusBroadcaster.layerAutoPullPolicy.pipe(Layer.provide(ProjectStore.layer)),
      ),
    ),
  ),
  // Empty until `OrtresdCheckoutGuard.layerRegister`, next to the runtime, fills it.
  Layer.provideMerge(OrtresdCheckoutGuard.layer),
  // Empty until `OrtresdUsagePlan.layerRegister`, next to the runtime, fills it.
  Layer.provideMerge(OrtresdUsagePlan.layer),
  // Empty until `OrtresdWorkflowCheck.layerRegister`, next to the runtime, fills it.
  Layer.provideMerge(OrtresdWorkflowCheck.layer),
  // Empty until the `layerRegister` of each, next to the runtime, fills it. Merged, because `pipe`
  // loses the types past 20 steps.
  Layer.provideMerge(
    Layer.mergeAll(
      OrtresdAcpManagement.layer,
      OrtresdAcpRegistry.layer,
      OrtresdClaudeInstances.layer,
      OrtresdCodexInstances.layer,
      OrtresdInstallation.layer,
      OrtresdProviderUpdate.layer,
      OrtresdResetCredits.layer,
      OrtresdSecrets.layer,
    ),
  ),
  // Empty until the `layerRegister` of each, next to the runtime, fills it.
  Layer.provideMerge(
    Layer.mergeAll(
      OrtresdThreadAgents.layer,
      OrtresdThreadCleanup.layer,
      OrtresdThreadCredentials.layer,
      OrtresdMcpCallers.layer,
      OrtresdThreadTitles.layer,
      OrtresdProviderInstances.layer,
      OrtresdProviderRefresh.layer,
    ),
  ),
  // Empty until `OrtresdPortDiscovery.layerPortDiscovery` and `OrtresdPreviews.layerManager` fill it.
  Layer.provideMerge(Layer.mergeAll(OrtresdPortDiscovery.layer, OrtresdPreviews.layer)),
  // Filled by `OrtresdDevices.layerDevice`, which is built below this.
  Layer.provideMerge(OrtresdDevices.layer),
  // Empty until the terminals below and `OrtresdTerminals.layerRegister`, next to the runtime, fill it.
  // `StorageCleanup`, next to the runtime, registers what ortresd asks of it.
  Layer.provideMerge(Layer.mergeAll(OrtresdTerminals.layer, OrtresdStorageCleanup.layer)),
  // Empty until `OrtresdProjectClones.layerRegister`, next to the runtime, fills it.
  Layer.provideMerge(OrtresdProjectClones.layer),
  // Empty until `OrtresdDispatch.layerRegister`, next to the runtime, fills it.
  Layer.provideMerge(OrtresdDispatch.layer),
  Layer.provideMerge(
    VcsStatusBroadcaster.layerFromEnvironment.pipe(
      Layer.provide(layerGitWorkflow),
      // The orchestration runtime also consumes the broadcaster (run
      // finalization), so the policy cannot read the store from the runtime's
      // output.
      Layer.provide(
        VcsStatusBroadcaster.layerAutoPullPolicy.pipe(Layer.provide(ProjectStore.layer)),
      ),
    ),
  ),
);

const layerCheckpointStore = CheckpointStore.layer.pipe(Layer.provide(layerVcsDriverRegistry));

const layerPortScanner = OrtresdPortDiscovery.layerPortDiscovery.pipe(
  Layer.provide(OrtresdPortDiscovery.layer),
);

const layerTerminal = OrtresdTerminals.layerManager(
  ProviderInstanceRegistryHydration.deriveProviderInstanceConfigMap,
).pipe(Layer.provide(layerPortScanner));

const layerPreview = Layer.empty.pipe(
  Layer.provideMerge(PreviewTunnel.layer),
  Layer.provideMerge(OrtresdPreviews.layerManager),
  Layer.provideMerge(layerPortScanner),
);

const layerDevice = OrtresdDevices.layerDevice.pipe(
  Layer.provide(OrtresdDevices.layer),
  Layer.provide(layerServerSettings),
);

const layerWorkspaceFileSystem = WorkspaceFileSystem.layer.pipe(
  Layer.provide(WorkspacePaths.layer),
  Layer.provide(layerWorkspaceEntries),
  Layer.provide(layerKnownWorkspaces),
);

const layerWorkspace = Layer.mergeAll(
  WorkspacePaths.layer,
  layerWorkspaceEntries,
  layerWorkspaceFileSystem,
  WorkspaceFolders.layer.pipe(
    Layer.provide(Layer.merge(ProjectStore.layer, OrtresdTables.layerTaskFolderStore)),
  ),
);

const layerProjectFaviconResolver = ProjectFaviconResolver.layer.pipe(
  Layer.provide(WorkspacePaths.layer),
  Layer.provide(T3ProjectFileLoader.layer),
);

const layerServerEnvironment = ServerEnvironment.layer.pipe(Layer.provide(ServerSecretStore.layer));

const layerAuth = AuthOwner.layerByOwner(EnvironmentAuth.layer, OrtresdSignIn.layer).pipe(
  Layer.provideMerge(layerPersistence),
  Layer.provide(layerServerEnvironment),
  Layer.provide(ServerSecretStore.layer),
);

const layerCloudManagedEndpointRuntime = Layer.mergeAll(
  layerRelayClient,
  AuthOwner.layerByOwner(
    CloudManagedEndpointRuntime.layer.pipe(
      Layer.provide(ServerSecretStore.layer),
      Layer.provide(layerRelayClient),
      Layer.provide(
        Layer.unwrap(
          Effect.gen(function* () {
            const config = yield* ServerConfig.ServerConfig;
            return RelayClientLedger.layer({ stateDir: config.stateDir });
          }),
        ),
      ),
    ),
    OrtresdConnect.layerRuntime,
    // What settles the owner is above this layer otherwise.
  ).pipe(Layer.provide(layerPersistence)),
);

const layerScheduledTaskWebhookOrigin = Layer.effect(
  ScheduledTaskWebhookOrigin,
  Effect.gen(function* () {
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    return Effect.gen(function* () {
      const [relayUrl, tunnelConfig] = yield* Effect.all([
        secrets.get(RELAY_URL_SECRET),
        secrets.get(CLOUD_ENDPOINT_RUNTIME_CONFIG),
      ]).pipe(Effect.orElseSucceed(() => [Option.none(), Option.none()] as const));
      if (Option.isNone(relayUrl) || Option.isNone(tunnelConfig)) {
        return { relayHookBaseUrl: null };
      }
      const config = decodeRuntimeConfig(new TextDecoder().decode(tunnelConfig.value));
      return {
        relayHookBaseUrl: relayHookBaseUrl({
          relayUrl: new TextDecoder().decode(relayUrl.value),
          tunnelName: Option.isSome(config) ? config.value.tunnelName : undefined,
        }),
      };
    });
  }),
);

const layerOrchestrationV2Runtime = RuntimeLayer.layerProduction.pipe(
  Layer.provide(
    WorkflowForge.layer.pipe(
      Layer.provide(layerIssueService),
      Layer.provide(layerPullRequestService),
      Layer.provide(RuntimeLayer.layerProjectService),
    ),
  ),
  Layer.provide(UsageLimitSources.layerResetFallback),
  Layer.provide(layerTaskFolders),
  Layer.provide(layerScheduledTaskWebhookOrigin),
  Layer.provide(layerCheckpointStore),
  Layer.provide(layerGitWorkflow),
  Layer.provide(
    RunFinalizationService.layerObserver.pipe(
      Layer.provide(ProjectionStoreV2.layer),
      Layer.provide(layerPullRequestService),
      Layer.provide(RuntimeLayer.layerProjectService),
    ),
  ),
);

const layerOrchestrationApplication = Layer.merge(
  CheckpointDiffQuery.layer,
  NativeChildWorkQuery.layer,
).pipe(Layer.provideMerge(layerCheckpointStore), Layer.provideMerge(layerOrchestrationV2Runtime));

const layerThreadPullRequestWorker = Layer.effectDiscard(
  ThreadPullRequestService.make.pipe(Effect.flatMap((service) => service.start())),
).pipe(Layer.provide(layerPullRequestService));

const layerProviderInstallationRefresh = Layer.effectDiscard(
  Effect.gen(function* () {
    const antigravity = yield* AntigravityInstallation.AntigravityInstallation;
    const codex = yield* CodexInstallation.CodexInstallation;
    const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
    const providers = yield* ProviderRegistry.ProviderRegistry;
    yield* Stream.merge(
      antigravity.changes.pipe(
        Stream.changesWith((a, b) => a.installedVersion === b.installedVersion),
        Stream.drop(1),
      ),
      codex.changes.pipe(
        Stream.changesWith((a, b) => a.installedVersion === b.installedVersion),
        Stream.drop(1),
      ),
    ).pipe(
      Stream.runForEach((state) =>
        instances.listInstances.pipe(
          Effect.flatMap((entries) =>
            Effect.forEach(
              entries.filter((instance) => instance.driverKind === state.driver),
              (instance) => providers.refreshInstance(instance.instanceId),
              { discard: true },
            ),
          ),
        ),
      ),
      Effect.forkScoped,
    );
  }),
);

// The desktop app and the background service start the server again after it exits.
const layerServerRestart = Layer.effect(
  DatabaseStorage.ServerRestart,
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    const launcher = yield* ServiceLauncherClient.ServiceLauncherClient;
    // As in runServerCommand, only the desktop app passes a bootstrap token; `serve --mode desktop` by hand has no supervisor.
    const desktopLaunched = config.mode === "desktop" && config.desktopBootstrapToken !== undefined;
    if (!desktopLaunched && !launcher.managed) return null;
    // Stop as a SIGTERM would: runMain's listener interrupts the server, so its shutdown path runs.
    return Effect.sync(() => void process.emit("SIGTERM"));
  }),
);

const layerRuntimeCoreDependenciesBase = Layer.mergeAll(
  AgentAwarenessRelay.layer,
  ProviderHostPathWatcher.layer.pipe(Layer.provide(layerDesktopHostChannel)),
  HeldHooksWaker.layer,
  ThreadReactors.layer.pipe(Layer.provide(layerPullRequestService)),
  StorageCleanup.layer.pipe(Layer.provide(ProjectionStoreV2.layer)),
  OrtresdDatabaseStorage.layerDatabaseStorage.pipe(
    Layer.provide(ProjectionMaintenance.layer),
    Layer.provide(layerServerRestart),
  ),
  layerThreadPullRequestWorker,
  KeepAwake.layer,
  Layer.effectDiscard(
    Effect.gen(function* () {
      yield* (yield* OrchestrationMilestones.OrchestrationMilestones).start();
    }),
  ).pipe(Layer.provide(OrchestrationMilestones.layer), Layer.provide(ProjectionStoreV2.layer)),
  ProviderUsageLimitsIngestion.layer,
  layerProviderInstallationRefresh,
  // Gives ortresd `assertCheckoutIdle`, which needs the runtime's ThreadManagementService.
  OrtresdCheckoutGuard.layerRegister,
  // Gives ortresd the usage service's cold state and the live registries' local models.
  OrtresdUsagePlan.layerRegister,
  // Gives ortresd `workflowWriteRefusal`, which needs the runtime's ThreadManagementService.
  OrtresdWorkflowCheck.layerRegister,
  // Gives ortresd the ACP catalog that ws.ts and the drivers share.
  OrtresdAcpRegistry.layerRegister,
  // Gives ortresd the provider instances behind its ACP session and provider management.
  OrtresdAcpManagement.layerRegister,
  // Gives ortresd the provider instances that a checked secret rebuilds.
  OrtresdSecrets.layerRegister,
  // Gives ortresd the project work around its clones and publishes.
  OrtresdProjectClones.layerRegister,
  // Gives ortresd the commands it has this server dispatch.
  OrtresdDispatch.layerRegister.pipe(Layer.provide(layerPullRequestService)),
  // Gives ortresd the credentials of the threads it runs.
  OrtresdThreadCredentials.layerRegister,
  // Gives ortresd the catalog that starts the ACP agents of its threads.
  OrtresdThreadAgents.layerRegister,
  // Gives ortresd the providers that write the titles of its threads.
  OrtresdThreadTitles.layerRegister,
  // Gives ortresd the provider instances, their sign-ins and their refresh.
  Layer.mergeAll(OrtresdProviderInstances.layerRegister, OrtresdProviderRefresh.layerRegister),
  // Gives ortresd what closes the terminals, tabs, devices and tasks of a deleted thread.
  OrtresdThreadCleanup.layerRegister.pipe(Layer.provide(ResourceCleanupService.layer)),
  // Gives ortresd the restore of a thread's missing worktree, for the terminals it opens.
  OrtresdTerminals.layerRegister,
  ProviderInstallation.layer,
  // Give ortresd what its Claude and Codex adapters need of the provider instances here.
  Layer.mergeAll(
    OrtresdClaudeInstances.layerRegister,
    OrtresdCodexInstances.layerRegister,
    OrtresdResetCredits.layerRegister,
  ),
  // Gives ortresd the checks, holds and refreshes around its runtime installs.
  OrtresdInstallation.layerRegister.pipe(Layer.provide(ProviderInstallation.layer)),
  // ortresd prunes them while it owns sign-in.
  AuthOwner.layerByOwner(ReplayMarkers.layer, Layer.empty),
)
  .pipe(
    Layer.provideMerge(layerOrchestrationApplication),
    // One hub, which the feeders above and the workflow store inside the runtime publish to.
    Layer.provideMerge(MilestoneHub.layer),
    Layer.provideMerge(Layer.merge(layerTaskFolders, LayoutCommandApprovalWrites.layer)),
    Layer.provideMerge(RuntimeLayer.layerEventInfrastructure),
    Layer.provideMerge(Layer.merge(ProjectStore.layer, ThreadSearch.layer)),
    Layer.provideMerge(SecretCheck.layer),
    Layer.provideMerge(SecretResolver.layer),
    // Above the settings it writes when a theme is applied.
    Layer.provideMerge(EnvironmentTheme.layer),
    Layer.provideMerge(layerServerSettings),
    Layer.provideMerge(layerSourceControlProviderRegistry),
    Layer.provideMerge(layerGit),
    Layer.provideMerge(layerVcs),
    Layer.provideMerge(Layer.mergeAll(layerTerminal, layerPreview, layerDevice)),
    Layer.provideMerge(layerPersistence),
  )
  .pipe(
    Layer.provideMerge(
      Layer.mergeAll(
        Keybindings.layer,
        EnvironmentTheme.layer,
        OrtresdUsageLimits.layer,
        InferenceRequests.layer,
        InferenceStops.layer,
        OrtresdInference.layerImageChecks,
        InferenceGatewayAccess.layerRefreshLinkedInstances,
      ),
    ),
    Layer.provideMerge(ProviderRegistry.layer),
    Layer.provideMerge(
      ProviderInstanceRegistryHydration.layer.pipe(Layer.provide(SqlitePersistence.layerConfig)),
    ),
    // Below provider hydration: Pi instances reach a linked server through the gateway from here.
    Layer.provideMerge(
      Layer.mergeAll(InferenceGatewayAccess.layer, OrtresdLocalEngines.layerManager).pipe(
        Layer.provideMerge(OrtresdInference.layerRegistry),
      ),
    ),
    Layer.provideMerge(InferenceDiscovery.layer),
    Layer.provideMerge(HarnessDiscovery.layer),
    // The shared agent library lives under the server's own base dir, so a dev or test server
    // started with --base-dir never reads or writes the live install's ~/.t3/library.
    Layer.provideMerge(
      Layer.unwrap(
        Effect.gen(function* () {
          const config = yield* ServerConfig.ServerConfig;
          return AgentAssetsScanner.makeLayer({ dataDirectory: config.baseDir });
        }),
      ).pipe(Layer.provide(ProjectStore.layer)),
    ),
    Layer.provideMerge(
      Layer.unwrap(
        Effect.gen(function* () {
          const config = yield* ServerConfig.ServerConfig;
          return MarketplaceManager.layerWithOptions({
            dataDirectory: config.baseDir,
            libraryDirectory: config.libraryDir,
          });
        }),
      ),
    ),
    // Below the marketplace, which turns installed agent templates into profiles; layers memoize
    // by reference, so the runtime layer shares it.
    Layer.provideMerge(AgentProfiles.layer),
    // One gate for the server, below hydration so the Claude adapter sees it: layers memoize by
    // reference, so the runtime layer shares it.
    Layer.provideMerge(ProviderInstallationGate.layer),
    // Provider hydration builds the Claude runner, which reports agents to the same scanner the
    // terminal and preview layers share.
    Layer.provideMerge(layerPortScanner),
    Layer.provideMerge(
      Layer.mergeAll(
        AntigravityInstallation.AntigravityInstallation.layer.pipe(
          Layer.provide(layerServerSettings),
        ),
        CodexInstallation.CodexInstallation.layer,
        OrtresdInstallOwner.layerOrtresdInstalls,
      ).pipe(Layer.provide(ManagedPolicy.layer)),
    ),
  );

const layerRuntimeCoreDependencies = layerRuntimeCoreDependenciesBase.pipe(
  Layer.provideMerge(layerPtyAdapter),
  Layer.provideMerge(AcpRegistrySupport.layerFromHost.pipe(Layer.provide(ProviderHostLive.layer))),
  // Above `OrtresdProviderAuth`, which may have ortresd renew the tokens it gives out.
  Layer.provideMerge(CodexManagedTokenBroker.layer),
  Layer.provideMerge(
    Layer.mergeAll(
      layerProviderEventLoggers,
      ModelManifest.layerModelCatalog.pipe(Layer.provideMerge(ModelManifest.layer)),
      ResetCreditCoordinator.layer,
      OrtresdResetCredits.layerClaims,
      ProviderLatestVersions.layer,
      OrtresdMcpSessions.layer,
      OrtresdProviderAuth.layerFromEnvironment,
    ),
  ),
  Layer.provideMerge(
    OpenCodeRuntime.layer.pipe(
      Layer.provide(
        Layer.unwrap(
          Effect.gen(function* () {
            const config = yield* ServerConfig.ServerConfig;
            return OpenCodeServerLedger.layer({ stateDir: config.stateDir });
          }),
        ),
      ),
    ),
  ),
  Layer.provideMerge(layerWorkspace),
  Layer.provideMerge(ProjectEnrichmentService.layerFromEnvironment),
  Layer.provideMerge(Layer.mergeAll(NativeAppIconResolver.layer, layerProjectFaviconResolver)),
  Layer.provideMerge(layerRepositoryIdentityResolver),
  Layer.provideMerge(layerServerEnvironment),
  Layer.provideMerge(layerAuth),
  Layer.provideMerge(
    Layer.mergeAll(AssetSigner.layer, EnvironmentKeys.layer, WorkspacePreviewRevisions.layer),
  ),
  Layer.provideMerge(ServerE2eeIdentity.layer.pipe(Layer.provide(SecureRandom.layerWebCrypto))),
  Layer.provideMerge(ServerSecretStore.layer),
  Layer.provideMerge(
    Layer.mergeAll(
      CloudCliTokenManager.layer.pipe(
        Layer.provide(ServerSecretStore.layer),
        Layer.provide(ExternalLauncher.layer),
      ),
      layerCloudManagedEndpointRuntime,
    ),
  ),
);

const layerRuntimeDependencies = layerRuntimeCoreDependencies.pipe(
  Layer.provideMerge(layerUsage),
  Layer.provideMerge(layerBackground),
  // The same layer the event sink uses; memoized, subscriptions and batch ranking share it.
  Layer.provideMerge(ThreadViewers.layer),
  Layer.provideMerge(layerResourceDiagnostics),
  // Tells ortresd what a triage session's context file says about this server.
  Layer.provideMerge(
    OrtresdTriage.layerRegister.pipe(
      Layer.provideMerge(TriageService.layer.pipe(Layer.provide(GitVcsDriver.layer))),
    ),
  ),
  // Layers memoize by reference, so this is the same policy the settings layer reads.
  Layer.provideMerge(ExternalLauncher.layer),
  Layer.provideMerge(RemoteOpenTargets.layer),
  Layer.provideMerge(DirectEndpoints.layer.pipe(Layer.provide(layerServerEnvironment))),
  Layer.provideMerge(ServerLifecycleEvents.layerFromEnvironment),
  // GitVcsDriver.layer is memoized and some of its build sites live outside this file, so the
  // fetch interval goes in context here, before the first build captures it.
  Layer.provideMerge(VcsAutomaticFetchInterval.layer.pipe(Layer.provide(layerServerSettings))),
  Layer.provide(NetService.layer),
);

const layerCommandReadiness = HttpRouter.middleware(
  (httpEffect) =>
    Effect.flatMap(ServerRuntimeStartup.ServerRuntimeStartup, (startup) =>
      startup.awaitCommandReady.pipe(Effect.orDie, Effect.andThen(httpEffect)),
    ),
  { global: true },
);

const layerMakeRoutes = Layer.mergeAll(
  Layer.mergeAll(
    HttpApiBuilder.layer(EnvironmentHttpApi).pipe(
      Layer.provide(AuthHttp.layer),
      Layer.provide(McpOAuthHttp.layer.pipe(Layer.provide(McpOAuth.layer))),
      Layer.provide(PeerClientPairingHttp.layer.pipe(Layer.provide(PeerClientPairing.layerIssuer))),
      Layer.provide(CloudHttp.layer),
      Layer.provide(OrchestrationHttp.layer),
      Layer.provide(PullRequestHttp.layer),
      Layer.provide(ProjectHttp.layer),
      Layer.provide(speechHttpApiLayer),
      Layer.provide(ServerHttp.layerServerEnvironmentHttpApi),
      Layer.provide(WebhookRoute.layer.pipe(Layer.provide(RelayDeliveryProof.layer))),
      Layer.provide(AuthHttp.layerAuthenticatedAuth),
      Layer.provide(ServerHttp.layerApiBodyLimit),
    ),
    ServerHttp.layerDesktopReadinessProofRoute,
    ServerHttp.layerAssetRoute,
    ServerHttp.layerAttachmentUploadRoute,
    GuestHttp.layer,
    LinkThreadHttp.layer,
    DeviceHubProxy.layer,
    ServerBrowserStream.routeLayer,
    PreviewTunnel.routeLayer,
    M3PluginHost.routeLayer,
    ServerHttp.layerStaticAndDevRoute,
    Ws.layer,
    speechStreamRouteLayer,
  ),
  McpHttpServer.layer.pipe(
    Layer.provide(ProviderAdapterRegistry.layerFromProviderInstanceRegistry),
    Layer.provide(McpOAuth.layerMcpClientAuthenticator),
    Layer.provide(ProjectionStoreV2.layer),
  ),
  InferenceGateway.routeLayer.pipe(
    Layer.provide(InferenceGateway.layer),
    Layer.provide(Layer.mergeAll(OrtresdInference.layerAdmission, InferenceRouting.layer)),
  ),
  // Follows delegated tasks running in linked environments, including after a restart.
  Layer.effectDiscard(
    RemoteDelegation.RemoteDelegation.pipe(Effect.flatMap((remote) => remote.start())),
  ),
).pipe(
  Layer.provide(
    OrtresdReviewGuides.layerReviewGuideService.pipe(Layer.provide(PullRequestReviewGuides.layer)),
  ),
  // delegate_task to a linked environment, from /mcp and the follower above.
  Layer.provide(RemoteDelegation.layer.pipe(Layer.provide(ProjectionStoreV2.layer))),
  // Links agents ask for: shown in a thread from /mcp, answered over WebSocket.
  Layer.provide(OrtresdPeerLinks.layerPeerLinkRequests),
  // Share the service so HTTP/WS clients single-flight reads and invalidate each other's cached patches.
  Layer.provide(layerPullRequestService),
  Layer.provide(layerThreadIssueService),
  Layer.provide(layerIssueService),
  // The same activity instance RunExecutionService reports to, by layer memoization.
  Layer.provide(
    ServerBrowser.layer.pipe(
      Layer.provide(
        Layer.mergeAll(
          DesktopBrowserChannel.layer,
          PreviewAgentActivity.layer,
          OrtresdPreviews.layerBrowser,
        ),
      ),
    ),
  ),
  Layer.provide(PreviewBrowser.layer),
  // Links to other environments, shared by clients (WebSocket) and agents (/mcp).
  Layer.provide(
    Layer.mergeAll(PeerForwarding.layer, PeerThreadRelay.layer, PeerClientPairing.layer).pipe(
      Layer.provideMerge(PeerMcpClient.layer),
      Layer.provideMerge(OrtresdPeerLinks.layerPeerLinks),
    ),
  ),
  Layer.provide(
    SpeechService.layer.pipe(
      Layer.provide(layerServerSettings),
      Layer.provide(SpeechModelStore.layer),
    ),
  ),
  Layer.provide(CloudSpeech.layer.pipe(Layer.provide(SecretResolver.layer))),
  Layer.provide(layerServerSettings),
  Layer.provide(OrtresdPreviews.layerAutomationBroker),
  Layer.provide(ServerSelfUpdate.layer.pipe(Layer.provide(layerDesktopAppUpdate))),
  Layer.provide(
    OrtresdProviderUpdate.layerRegister.pipe(Layer.provideMerge(ProviderMaintenanceRunner.layer)),
  ),
  Layer.provide(layerCommandReadiness),
  Layer.provide(ServerHttp.layerBrowserApiCors),
  Layer.provide(ServerHttp.layerHttpCompression),
);

const layerMakeServer = Layer.unwrap(
  Effect.gen(function* () {
    const config = yield* ServerConfig.ServerConfig;
    // Before anything opens the database: one server per T3 home.
    const ownership = yield* ServerOwnership.acquireServerOwnership(config.serverRuntimeStatePath);
    const activation = yield* Deferred.make<void>();
    const awaitActivation = Deferred.await(activation);
    const layerActivation = Layer.succeed(ServerActivation.ServerActivation, awaitActivation);
    const runtimeStateParked = yield* Deferred.make<void>();
    const tailscaleParked = yield* Deferred.make<void>();
    const cloudLinkParked = yield* Deferred.make<void>();
    const routesReady = yield* Deferred.make<void>();
    const layerLauncher = ServiceLauncherClient.layer;

    // fixPath rewrites PATH, so pin the launcher the shell chose before it does.
    const invokedAs = (yield* resolveLauncherPath) ?? (yield* HostProcess.InvokedAs);
    yield* fixPath({ shellEnvironmentPrepared: config.shellEnvironmentPrepared });

    const layerHttpListening = Layer.effectDiscard(
      Effect.gen(function* () {
        yield* HttpServer.HttpServer;
        const startup = yield* ServerRuntimeStartup.ServerRuntimeStartup;
        yield* startup.markHttpListening;
      }),
    );
    const layerDesktopReadySignal = Layer.effectDiscard(
      Effect.gen(function* () {
        const startup = yield* ServerRuntimeStartup.ServerRuntimeStartup;
        const receiver = yield* DesktopHostChannel.DesktopHostChannel;
        yield* startup.awaitCommandReady.pipe(
          Effect.andThen(receiver.announceServerReady),
          Effect.ignore,
          Effect.forkScoped,
        );
      }),
    );
    const layerRuntimeState = Layer.effectDiscard(
      Effect.gen(function* () {
        yield* Deferred.succeed(runtimeStateParked, undefined).pipe(Effect.orDie);
        yield* awaitActivation;
        const server = yield* HttpServer.HttpServer;
        const listener = yield* localListener(yield* SidecarHost, server.address);
        if (listener === undefined) return;

        const launcher = yield* ServiceLauncherClient.ServiceLauncherClient;
        const state = yield* makePersistedServerRuntimeState({
          config,
          port: listener.port,
          serviceManaged: launcher.managed,
          managedPolicy: yield* ManagedPolicy.loadedPolicy(yield* ManagedPolicy.ManagedPolicy),
        });
        yield* ownership
          .publish(state)
          .pipe(
            Effect.catchCause((cause) =>
              Effect.logWarning("Failed to persist server runtime state", { cause }),
            ),
          );
      }),
    );
    const tailscaleServeRootHolder = (target: { readonly host: string; readonly port: number }) =>
      readTailscaleServeRootHolder(config.tailscaleServePort, target);
    const layerTailscaleServe = config.tailscaleServeEnabled
      ? Layer.effectDiscard(
          Effect.acquireRelease(
            Effect.gen(function* () {
              yield* Deferred.succeed(tailscaleParked, undefined).pipe(Effect.orDie);
              yield* awaitActivation;
              const server = yield* HttpServer.HttpServer;
              const listener = yield* localListener(yield* SidecarHost, server.address);
              if (listener === undefined) return null;

              const { port: localPort, urlHost: localHost } = listener;
              const route = {
                localPort,
                urlHost: localHost,
                localHost: localHost.replace(/^\[|\]$/gu, ""),
                servePort: config.tailscaleServePort,
              };
              const holder = yield* tailscaleServeRootHolder({
                host: route.localHost,
                port: localPort,
              }).pipe(Effect.orElseSucceed(() => "unreadable" as const));
              if (holder === "other" || holder === "unreadable") {
                yield* Effect.logWarning(
                  holder === "other"
                    ? "Tailscale Serve left off; its port already serves another server or app"
                    : "Tailscale Serve left off; its current routes could not be read",
                  { localPort, servePort: config.tailscaleServePort },
                );
                return route;
              }
              return yield* ensureTailscaleServe({
                localPort,
                servePort: config.tailscaleServePort,
                localHost,
              }).pipe(
                Effect.as(route),
                Effect.tap(() =>
                  Effect.logInfo("Tailscale Serve configured", {
                    localPort,
                    servePort: config.tailscaleServePort,
                  }),
                ),
                Effect.catch((cause) =>
                  Effect.logWarning(
                    cause._tag === "TailscaleCommandExitError" &&
                      cause.stderrDiagnostic === "unsupported-target"
                      ? `Tailscale Serve left off; this Tailscale install can only proxy to localhost, not ${localHost}. Bind --host 127.0.0.1 or 0.0.0.0 instead`
                      : "Failed to configure Tailscale Serve",
                    { cause, localPort, servePort: config.tailscaleServePort },
                  ).pipe(Effect.as(null)),
                ),
              );
            }),
            (configured) =>
              configured
                ? Effect.all(
                    [
                      readTailscaleServeRoutesTo({
                        host: configured.localHost,
                        port: configured.localPort,
                      }),
                      readTailscaleStatus,
                    ],
                    { concurrency: 2 },
                  ).pipe(
                    // Another service may hold the root route by now, or it may sit under a
                    // former name, where `off` would act on the current one; only ours goes.
                    Effect.map(([routes, status]) =>
                      routes.some(
                        (route) =>
                          route.servePort === configured.servePort &&
                          route.mount === "/" &&
                          route.owner === undefined &&
                          route.ambiguous === undefined &&
                          route.host?.toLowerCase() === status.magicDnsName?.toLowerCase(),
                      ),
                    ),
                    Effect.orElseSucceed(() => false),
                    Effect.flatMap((ours) =>
                      ours
                        ? disableTailscaleServe({ servePort: configured.servePort }).pipe(
                            Effect.tap(() =>
                              Effect.logInfo("Tailscale Serve disabled", {
                                servePort: configured.servePort,
                              }),
                            ),
                          )
                        : Effect.logInfo(
                            "Tailscale Serve left on; its root route is not known to be ours",
                            {
                              servePort: configured.servePort,
                            },
                          ),
                    ),
                    Effect.catch((cause) =>
                      Effect.logWarning("Failed to disable Tailscale Serve", {
                        cause,
                        servePort: configured.servePort,
                      }),
                    ),
                  )
                : Effect.void,
          ).pipe(
            // Startup is not the only time the route can go stale, so whoever finds it on a dead
            // port takes it back.
            Effect.tap((configured) =>
              configured === null
                ? Effect.void
                : Effect.sleep("30 seconds").pipe(
                    Effect.andThen(
                      tailscaleServeRootHolder({
                        host: configured.localHost,
                        port: configured.localPort,
                      }),
                    ),
                    Effect.flatMap((holder) =>
                      holder === "dead"
                        ? ensureTailscaleServe({
                            localPort: configured.localPort,
                            servePort: configured.servePort,
                            localHost: configured.urlHost,
                          }).pipe(
                            Effect.andThen(
                              Effect.logInfo("Tailscale Serve repaired", {
                                localPort: configured.localPort,
                                servePort: configured.servePort,
                              }),
                            ),
                          )
                        : Effect.void,
                    ),
                    Effect.ignore,
                    Effect.forever,
                    Effect.forkScoped,
                  ),
            ),
          ),
        ).pipe(Layer.provide(NetService.layer))
      : Layer.empty;
    const layerCloudDesiredLinkReconcile = Layer.effectDiscard(
      Effect.gen(function* () {
        const cloudLink = yield* CloudLink.CloudLink;
        // CloudLink unlinks on startup when the policy turns Connect off; nothing to restore.
        if (!ManagedLimits.allowsConnect(yield* ManagedPolicy.ManagedPolicy)) {
          yield* Deferred.succeed(cloudLinkParked, undefined).pipe(Effect.orDie);
          return;
        }
        const releaseManagedTunnel = cloudLink.releaseManagedTunnelOnShutdown().pipe(
          Effect.timeout("10 seconds"),
          Effect.tap((released) =>
            released ? Effect.logInfo("Released the managed tunnel on shutdown") : Effect.void,
          ),
          Effect.catchCause((cause) =>
            Effect.logWarning(
              "Failed to release the managed tunnel on shutdown; the next link reuses it",
              { errors: Cause.prettyErrors(cause).map((error) => error.message) },
            ),
          ),
          Effect.asVoid,
        );
        // Trials own cleanup immediately after the old server exits, retaining tunnels for commit/rollback unless explicitly stopped.
        // Other runtimes wait for activation so failed standbys cannot tear down active tunnels.
        const cleanupBeforeActivation = yield* pendingServiceUpdateExists;
        if (cleanupBeforeActivation) {
          yield* Effect.addFinalizer(() => releaseManagedTunnel);
        }
        yield* ServerActivation.forkParked(
          Effect.gen(function* () {
            if (!cleanupBeforeActivation) {
              yield* Effect.addFinalizer(() => releaseManagedTunnel);
            }
            const server = yield* HttpServer.HttpServer;
            const listener = yield* localListener(yield* SidecarHost, server.address);
            if (listener === undefined) return;
            const localScheme = isMtlsEnabled(config) ? "https" : "http";
            const localOrigin = `${localScheme}://${listener.urlHost}:${listener.port}`;
            const endpointRuntime = yield* CloudManagedEndpointRuntime.CloudManagedEndpointRuntime;
            const runManagedTunnelRecovery = yield* makeManagedTunnelRecovery({
              recover: (config: RelayManagedEndpointRuntimeConfig) =>
                cloudLink.recoverManagedTunnel(localOrigin, config, {
                  retryRuntimeFailures: true,
                }),
              isRetryable: (error) =>
                CloudLink.shouldRetryCloudLink(error) &&
                error._tag !== "CloudLinkEndpointUnavailableError",
            });
            const recoverManagedTunnel = (config: RelayManagedEndpointRuntimeConfig) =>
              runManagedTunnelRecovery(config).pipe(
                Effect.tap((recovered) =>
                  recovered
                    ? Effect.logInfo("Ortres Connect managed tunnel recovered")
                    : Effect.void,
                ),
                Effect.catchCause((cause) =>
                  Cause.hasInterrupts(cause)
                    ? Effect.interrupt
                    : Effect.logWarning("Failed to recover the Ortres Connect managed tunnel", {
                        cause,
                      }),
                ),
              );
            yield* endpointRuntime.recoveryRequests.pipe(
              Stream.runForEach(recoverManagedTunnel),
              Effect.forkScoped,
            );
            yield* watchManagedTunnelOrigin({
              localOrigin,
              readIngressOrigin: endpointRuntime.inspectConnector.pipe(
                Effect.map((connector) => connector?.origin ?? null),
              ),
              // Like startup, a publish-only link never routes the tunnel to this host.
              register: CloudCliState.readCliDesiredLinkMode.pipe(
                Effect.flatMap((mode) =>
                  mode === "publish_only"
                    ? Effect.void
                    : cloudLink
                        .registerManagedTunnelRecovery(localOrigin)
                        .pipe(
                          Effect.flatMap((registration) =>
                            registration.status === "recovery_required"
                              ? endpointRuntime.requestRecovery(registration.config)
                              : Effect.void,
                          ),
                        ),
                ),
              ),
            }).pipe(Effect.forkScoped);
            const wantsCliLink = hasCloudPublicConfig
              ? yield* CloudCliState.readCliDesiredCloudLink.pipe(
                  Effect.catch((cause) =>
                    Effect.logWarning("Failed to read the desired Ortres Connect link", {
                      cause,
                    }).pipe(Effect.as(false)),
                  ),
                )
              : false;
            // Recover reads so this fiber still registers and consumes recovery requests.
            const desiredCliLinkMode = wantsCliLink
              ? yield* CloudCliState.readCliDesiredLinkMode.pipe(
                  Effect.catch((cause) =>
                    Effect.logWarning("Failed to read the desired Ortres Connect link mode", {
                      cause,
                    }).pipe(Effect.as("managed" as const)),
                  ),
                )
              : null;
            // Publish-only links must not expose the host through old managed configs.
            const startedConfirmed =
              desiredCliLinkMode === "publish_only"
                ? false
                : yield* cloudLink.startManagedTunnelIfOriginConfirmed(localOrigin).pipe(
                    Effect.catch((cause) =>
                      Effect.logWarning("Failed to start the confirmed Ortres Connect tunnel", {
                        cause,
                      }).pipe(Effect.as(false)),
                    ),
                  );
            const startStoredManagedTunnel = cloudLink
              .startManagedTunnelIfOriginConfirmed(localOrigin, {
                requireConfirmedOrigin: false,
              })
              .pipe(
                Effect.tap((started) =>
                  started
                    ? Effect.logWarning(
                        "Ortres Connect started the stored tunnel without relay confirmation",
                      )
                    : Effect.void,
                ),
                Effect.catch((cause) =>
                  Effect.logWarning("Failed to start the stored Ortres Connect tunnel", { cause }),
                ),
                Effect.asVoid,
              );
            const registerManagedTunnel = retryManagedTunnelRegistration(
              cloudLink.registerManagedTunnelRecovery(localOrigin, {
                retryRuntimeFailures: true,
              }),
              (error) =>
                CloudLink.shouldRetryCloudLink(error) &&
                error._tag !== "CloudLinkEndpointUnavailableError",
              startedConfirmed ? Effect.void : startStoredManagedTunnel,
            ).pipe(
              Effect.tap((result) =>
                result.status === "ready"
                  ? Effect.logInfo("Ortres Connect managed tunnel recovery registered")
                  : Effect.void,
              ),
              Effect.catchCause((cause) =>
                Cause.hasInterrupts(cause)
                  ? Effect.interrupt
                  : Effect.logWarning("Failed to register Ortres Connect managed tunnel recovery", {
                      cause,
                    }).pipe(Effect.as({ status: "unavailable" as const })),
              ),
            );
            // Jitter registrations so update waves do not hit the relay simultaneously.
            if (!startedConfirmed && desiredCliLinkMode !== "publish_only") {
              const jitter = yield* Random.nextIntBetween(
                0,
                Duration.toMillis(MANAGED_TUNNEL_FIRST_REGISTRATION_JITTER),
              );
              yield* Effect.sleep(Duration.millis(jitter));
            }
            const registration =
              desiredCliLinkMode === "publish_only"
                ? { status: "not_linked" as const }
                : yield* registerManagedTunnel;
            if (registration.status === "unavailable" && !startedConfirmed) {
              yield* startStoredManagedTunnel;
            }
            const startupAction = managedTunnelStartupAction({ wantsCliLink, registration });
            if (startupAction.action === "request_recovery") {
              yield* endpointRuntime.requestRecovery(startupAction.config);
            }
            if (startupAction.action === "reconcile_link") {
              const reconciledMode = yield* cloudLink
                .reconcileDesiredLinkIfStillDesired(localOrigin)
                .pipe(
                  (reconcile) =>
                    retryDesiredLinkReconcile(reconcile, CloudLink.shouldRetryCloudLink, (cause) =>
                      Effect.logWarning(
                        "Ortres Connect relay is still unavailable; retrying the desired link in the background",
                        { cause },
                      ),
                    ),
                  Effect.tap((mode) =>
                    mode === null
                      ? Effect.void
                      : Effect.logInfo("Ortres Connect desired link reconciled on startup"),
                  ),
                  Effect.catch((cause) =>
                    Effect.logWarning(
                      "Failed to reconcile Ortres Connect desired link on startup",
                      {
                        cause,
                      },
                    ).pipe(Effect.as(null)),
                  ),
                );
              if (reconciledMode === "managed") {
                const afterReconcile = yield* registerManagedTunnel;
                if (afterReconcile.status === "recovery_required") {
                  yield* endpointRuntime.requestRecovery(afterReconcile.config);
                }
              }
            }
          }),
        );
        yield* Deferred.succeed(cloudLinkParked, undefined).pipe(Effect.orDie);
      }),
    );

    const layerRuntimeServices = ServerRuntimeStartup.layerWithOptions({
      activate: Deferred.succeed(activation, undefined).pipe(Effect.asVoid),
      abort: (error) => Deferred.die(activation, error).pipe(Effect.asVoid),
      awaitAuxiliaryParked: Effect.all(
        [
          Deferred.await(runtimeStateParked),
          Deferred.await(cloudLinkParked),
          Deferred.await(routesReady),
          ...(config.tailscaleServeEnabled ? [Deferred.await(tailscaleParked)] : []),
        ],
        { concurrency: "unbounded" },
      ).pipe(Effect.asVoid),
    }).pipe(Layer.provideMerge(layerRuntimeDependencies), Layer.provide(layerLauncher));

    const layerRoutes = HttpRouter.serve(layerMakeRoutes.pipe(Layer.provide(layerLauncher)), {
      disableLogger: !config.logWebSocketEvents,
      routerConfig: HTTP_ROUTER_CONFIG,
    }).pipe(Layer.tap(() => Deferred.succeed(routesReady, undefined).pipe(Effect.orDie)));
    const layerProjectSettingsOverrideSweep = Layer.effectDiscard(
      ServerActivation.forkParked(ProjectSettingsOverrideSweep.sweep.pipe(Effect.ignore)),
    );
    const layerBackgroundShellPathRefresh = config.shellEnvironmentPrepared
      ? Layer.empty
      : Layer.effectDiscard(
          ServerActivation.forkParked(refreshPathFromLoginShell().pipe(Effect.ignore)),
        );
    const layerServerApplication = Layer.mergeAll(
      layerRoutes,
      layerHttpListening,
      layerDesktopReadySignal,
      layerRuntimeState.pipe(Layer.provide(layerLauncher)),
      layerTailscaleServe,
      AuthOwner.layerByOwner(
        layerCloudDesiredLinkReconcile,
        OrtresdConnect.layerStart(Deferred.succeed(cloudLinkParked, undefined).pipe(Effect.asVoid)),
      ),
      layerProjectSettingsOverrideSweep,
      layerBackgroundShellPathRefresh,
      HeapSnapshot.layer,
      HeapTrim.layer,
    );

    return layerServerApplication.pipe(
      Layer.provide(
        AuthOwner.layerByOwner(
          CloudLink.layer.pipe(Layer.provideMerge(ConnectReachability.layer)),
          OrtresdConnect.layerLink,
        ),
      ),
      Layer.provideMerge(layerRuntimeServices),
      Layer.provideMerge(
        McpSessionRegistry.layer.pipe(
          Layer.provide(ServerEnvironment.layer.pipe(Layer.provide(ServerSecretStore.layer))),
        ),
      ),
      Layer.provide(layerActivation),
      Layer.provideMerge(layerHttpServer),
      Layer.provide(layerApplicationObservability),
      Layer.provideMerge(FetchHttpClient.layer),
      Layer.provide(VcsProcess.layer),
      Layer.provideMerge(AgentScopeLive.layer),
      Layer.provideMerge(layerPlatformServices),
      Layer.provideMerge(FeatureFlags.layer),
      Layer.provide(Layer.succeed(HostProcess.InvokedAs, invokedAs)),
    );
  }),
).pipe(Layer.provide(ProcessRunner.layer));

export const runServer = Layer.launch(
  // For the layers above whose spawner requirement is not met by one of them.
  layerMakeServer.pipe(
    Layer.provide(ProcessLauncher.layerServer.pipe(Layer.provide(layerSpawner))),
  ),
);
