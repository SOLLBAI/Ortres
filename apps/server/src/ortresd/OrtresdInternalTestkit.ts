import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { HttpRouter, HttpServer, HttpServerRequest } from "effect/http";
import { type Rpc, type RpcGroup, RpcSerialization, RpcServer } from "effect/rpc";

import * as OrtresdInternal from "./OrtresdInternal.ts";
import { OrtresdAuthRpcs } from "./OrtresdAuthRpcs.ts";
import { OrtresdDevicesRpcs } from "./OrtresdDevicesRpcs.ts";
import { OrtresdThreadsRpcs } from "./OrtresdThreadsRpcs.ts";

const deferral = { _tag: "OrtresdDefer" };

/** A fake ortresd from before it could run ACP agents. */
const acpRegistryUnknown = {
  "internal.acpRegistry.connect": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.dispatchContinuation": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.events": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.resolved": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.continuationDispatched": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.clearContinuation": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.continuationRunEndedWithoutStarting": () =>
    Effect.die("Unknown request tag"),
  "internal.acpRegistry.releaseContinuation": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.setMcpSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.clearMcpSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.recordHtmlRender": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.takeHtmlRender": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.toolResultEpoch": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.recordToolResult": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.acceptUrlAuthentication": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.signIn": () => Stream.die("Unknown request tag"),
  "internal.acpRegistry.signInRespond": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.signInStop": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.openSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.closeSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.readSession": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.hasPendingBackgroundWork": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.ensureThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.resumeThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.startTurn": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.compactThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.steerTurn": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.awaitBackgroundTasks": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.interruptTurn": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.respondToRuntimeRequest": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.readThreadSnapshot": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.rollbackThread": () => Effect.die("Unknown request tag"),
  "internal.acpRegistry.forkThread": () => Effect.die("Unknown request tag"),
};

/** A fake ortresd that holds no preview sessions. */
const previewsUnknown = {
  "internal.preview.prepareOpen": () => Effect.die("Unknown request tag"),
  "internal.preview.publishOpen": () => Effect.die("Unknown request tag"),
  "internal.preview.reportStatus": () => Effect.die("Unknown request tag"),
  "internal.preview.markHeadless": () => Effect.die("Unknown request tag"),
  "internal.preview.announce": () => Effect.die("Unknown request tag"),
  "internal.preview.requestReveal": () => Effect.die("Unknown request tag"),
  "internal.preview.resize": () => Effect.die("Unknown request tag"),
  "internal.preview.adjust": () => Effect.die("Unknown request tag"),
  "internal.preview.close": () => Effect.die("Unknown request tag"),
  "internal.preview.list": () => Effect.die("Unknown request tag"),
  "internal.preview.events": () => Stream.die("Unknown request tag"),
  "internal.preview.reportProfiles": () => Effect.die("Unknown request tag"),
  "internal.preview.withdrawProfiles": () => Effect.die("Unknown request tag"),
  "internal.preview.profiles": () => Effect.die("Unknown request tag"),
  "internal.previewAutomation.connect": () => Stream.die("Unknown request tag"),
  "internal.previewAutomation.focusHost": () => Effect.die("Unknown request tag"),
  "internal.previewAutomation.respond": () => Effect.die("Unknown request tag"),
  "internal.previewAutomation.invoke": () => Effect.die("Unknown request tag"),
};

/** The writes of a fake ortresd that leaves the tables it would own to this server. */
export const tableDeferrals = {
  ...acpRegistryUnknown,
  ...previewsUnknown,
  "internal.host.environment": () => Effect.succeed(null),
  "internal.databaseStorage.activate": () => Effect.die(deferral),
  "internal.databaseStorage.status": () => Stream.die(deferral),
  "internal.databaseStorage.requestReclaim": () => Effect.die(deferral),
  "internal.peerLinks.activate": () => Effect.die(deferral),
  "internal.peerLinks.list": () => Effect.die(deferral),
  "internal.peerLinks.link": () => Effect.die(deferral),
  "internal.peerLinks.unlink": () => Effect.die(deferral),
  "internal.peerLinks.answerRequest": () => Effect.die(deferral),
  "internal.peerLinks.request": () => Effect.die(deferral),
  "internal.peerLinks.resolve": () => Effect.die(deferral),
  "internal.peerLinks.recordOutcome": () => Effect.die(deferral),
  "internal.peerLinks.recordExpiry": () => Effect.die(deferral),
  "internal.scheduledTasks.activate": () => Effect.die(deferral),
  "internal.scheduledTasks.streamChanges": () => Stream.die(deferral),
  "internal.scheduledTasks.upsert": () => Effect.die(deferral),
  "internal.scheduledTasks.setEnabled": () => Effect.die(deferral),
  "internal.scheduledTasks.delete": () => Effect.die(deferral),
  "internal.scheduledTasks.deleteForThread": () => Effect.die(deferral),
  "internal.scheduledTasks.moveThreadTasks": () => Effect.die(deferral),
  "internal.scheduledTasks.runNow": () => Effect.die(deferral),
  "internal.scheduledTasks.rotateWebhookToken": () => Effect.die(deferral),
  "internal.scheduledTasks.triggerWebhook": () => Effect.die(deferral),
  "internal.pullRequests.refreshed": () => Effect.succeed(null),
  "internal.reviewGuides.get": () => Effect.die(deferral),
  "internal.reviewGuides.generate": () => Effect.die(deferral),
  "internal.orchestration.cleanupAttachments": () => Effect.die(deferral),
  "internal.orchestration.takeOver": () => Effect.die(deferral),
  "internal.orchestration.scheduleEffectWork": () => Stream.die(deferral),
  "internal.orchestration.finishEffectAttempt": () => Effect.succeed(null),
  "internal.orchestration.wakeEffectWork": () => Effect.succeed(null),
  "internal.orchestration.planThreadCreate": () => Effect.die(deferral),
  "internal.orchestration.replayThread": () => Effect.succeed(null),
  "internal.orchestration.streamThread": () => Stream.die(deferral),
  "internal.orchestration.threadCommits": () => Effect.succeed(null),
  "internal.background.configure": () => Effect.die("Unknown request tag"),
  "internal.background.report": () => Effect.die("Unknown request tag"),
  "internal.background.removeClient": () => Effect.die("Unknown request tag"),
  "internal.background.snapshot": () => Effect.die("Unknown request tag"),
  "internal.background.shouldRun": () => Effect.die("Unknown request tag"),
  "internal.resources.run": () => Stream.die(deferral),
  "internal.resources.subscribe": () => Stream.die(deferral),
  "internal.resources.latest": () => Effect.die(deferral),
  "internal.resources.refresh": () => Effect.die(deferral),
  "internal.resources.history": () => Effect.die(deferral),
  "internal.resources.retry": () => Effect.die(deferral),
  "internal.resources.processTable": () => Effect.die(deferral),
  "internal.resources.attribute": () => Effect.die(deferral),
  "internal.resources.desktop": () => Effect.die(deferral),
  "internal.localEngines.list": () => Effect.die(deferral),
  "internal.localEngines.control": () => Effect.die(deferral),
  "internal.localEngines.update": () => Effect.die(deferral),
  "internal.localEngines.manageModel": () => Effect.die(deferral),
  "internal.localEngines.saveConfig": () => Effect.die(deferral),
  "internal.localEngines.getLogs": () => Effect.die(deferral),
  "internal.secrets.read": () => Effect.die(deferral),
  "internal.secrets.invalidate": () => Effect.die(deferral),
  "internal.usageLimits.settings": () => Effect.die(deferral),
  "internal.usageLimits.current": () => Effect.die(deferral),
  "internal.usageLimits.refresh": () => Effect.die(deferral),
  "internal.usageLimits.changes": () => Stream.die(deferral),
  "internal.usageLimits.consume": () => Effect.die(deferral),
  "internal.providerResetCredit.redeem": () => Effect.die(deferral),
  "internal.inference.settings": () => Effect.die(deferral),
  "internal.inference.current": () => Effect.die(deferral),
  "internal.inference.refresh": () => Effect.die(deferral),
  "internal.inference.changes": () => Stream.die(deferral),
  "internal.inference.checkImages": () => Effect.die(deferral),
  "internal.inference.admit": () => Stream.die(deferral),
  "internal.providerAuth.register": () => Stream.die(deferral),
  "internal.providerAuth.registerChatGpt": () => Stream.die(deferral),
  "internal.providerAuth.registerCursor": () => Stream.die(deferral),
  "internal.providerAuth.registerAntigravity": () => Stream.die(deferral),
  "internal.providerAuth.signedInElsewhere": () => Effect.die(deferral),
  "internal.providerAuth.chatGptProfile": () => Effect.die(deferral),
  "internal.providerAuth.chatGptAccess": () => Effect.die(deferral),
  "internal.providerAuth.answer": () => Effect.die(deferral),
  "internal.providerAuth.removeMethod": () => Effect.die(deferral),
  "internal.providerAuth.start": () => Effect.die(deferral),
  "internal.providerAuth.respond": () => Effect.die(deferral),
  "internal.providerAuth.complete": () => Effect.die(deferral),
  "internal.providerAuth.cancel": () => Effect.die(deferral),
  "internal.providerAuth.logout": () => Effect.die(deferral),
  "internal.providerAuth.subscribe": () => Stream.die(deferral),
  "internal.providerAuth.invalidate": () => Effect.die(deferral),
  "internal.providerAuth.refreshMethods": () => Effect.die(deferral),
  "internal.providerInstall.start": () => Effect.die(deferral),
  "internal.providerInstall.cancel": () => Effect.die(deferral),
  "internal.providerInstall.remove": () => Effect.die(deferral),
  "internal.providerInstall.subscribe": () => Stream.die(deferral),
  "internal.previewPorts.register": () => Effect.die(deferral),
  "internal.previewPorts.scan": () => Effect.die(deferral),
  "internal.previewPorts.retain": () => Stream.die(deferral),
  "internal.previewPorts.subscribe": () => Stream.die(deferral),
  "internal.previewPorts.stop": () => Effect.die(deferral),
  "internal.terminal.start": () => Effect.die("Unknown request tag"),
  "internal.storageCleanup.sweep": () => Effect.die(deferral),
  "internal.terminal.open": () => Effect.die("Unknown request tag"),
  "internal.terminal.getShell": () => Effect.die("Unknown request tag"),
  "internal.terminal.write": () => Effect.die("Unknown request tag"),
  "internal.terminal.resize": () => Effect.die("Unknown request tag"),
  "internal.terminal.clear": () => Effect.die("Unknown request tag"),
  "internal.terminal.close": () => Effect.die("Unknown request tag"),
  "internal.terminal.closeOnSettle": () => Effect.die("Unknown request tag"),
  "internal.terminal.closeIdle": () => Effect.die("Unknown request tag"),
  "internal.terminal.hasActiveSubprocess": () => Effect.die("Unknown request tag"),
  "internal.terminal.attach": () => Stream.die("Unknown request tag"),
  "internal.terminal.observe": () => Stream.die("Unknown request tag"),
  "internal.terminal.events": () => Stream.die("Unknown request tag"),
  "internal.terminal.metadata": () => Stream.die("Unknown request tag"),
  "internal.projectClones.start": () => Effect.die(deferral),
  "internal.projectClones.cancel": () => Effect.die(deferral),
  "internal.projectClones.retry": () => Effect.die(deferral),
  "internal.projectClones.discard": () => Effect.die(deferral),
  "internal.projectClones.get": () => Effect.die(deferral),
  "internal.projectClones.subscribe": () => Stream.die(deferral),
  "internal.tasks.streamChanges": () => Stream.die(deferral),
  "internal.tasks.create": () => Effect.die(deferral),
  "internal.tasks.update": () => Effect.die(deferral),
  "internal.tasks.setStatus": () => Effect.die(deferral),
  "internal.tasks.claim": () => Effect.die(deferral),
  "internal.tasks.confirm": () => Effect.die(deferral),
  "internal.tasks.assign": () => Effect.die(deferral),
  "internal.tasks.addUpdate": () => Effect.die(deferral),
  "internal.tasks.delete": () => Effect.die(deferral),
  "internal.teamWorkspace.save": () => Effect.die(deferral),
  "internal.teamWorkspace.claimRequest": () => Effect.die(deferral),
  "internal.teamWorkspace.releaseRequest": () => Effect.die(deferral),
  "internal.teamWorkspace.moveTeam": () => Effect.die(deferral),
  "internal.taskFolders.put": () => Effect.die(deferral),
  "internal.taskFolders.remove": () => Effect.die(deferral),
};

/** The rest of a fake ortresd that only a test of other methods connects to. */
export const vcsDeferrals = {
  "internal.ping": () => Effect.succeed("pong" as const),
  "internal.ticks": () => Stream.die(deferral),
  "internal.vcs.streamBranchStatus": () => Stream.die(deferral),
  "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
  "internal.vcs.streamBranchChanges": () => Stream.die(deferral),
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
  "internal.vcs.nodeRequests": () => Stream.never,
  "internal.vcs.answer": () => Effect.succeed(null),
};

export const devicesDeferrals = {
  "internal.devices.settings": () => Effect.die(deferral),
  "internal.devices.testHost": () => Effect.die(deferral),
  "internal.devices.easAccount": () => Effect.die(deferral),
  "internal.devices.simlockIdentity": () => Effect.die(deferral),
  "internal.devices.agentTarget": () => Effect.die(deferral),
  "internal.devices.agentLauncher": () => Effect.die(deferral),
  "internal.devices.state": () => Effect.die(deferral),
  "internal.devices.stream": () => Stream.die(deferral),
  "internal.devices.configure": () => Effect.die(deferral),
  "internal.devices.list": () => Effect.die(deferral),
  "internal.devices.updateTool": () => Effect.die(deferral),
  "internal.devices.inspect": () => Effect.die(deferral),
  "internal.devices.retryHost": () => Effect.die(deferral),
  "internal.devices.open": () => Effect.die(deferral),
  "internal.devices.close": () => Effect.die(deferral),
  "internal.devices.shutdown": () => Effect.die(deferral),
  "internal.devices.detail": () => Effect.die(deferral),
  "internal.devices.action": () => Effect.die(deferral),
  "internal.devices.screenshot": () => Effect.die(deferral),
  "internal.devices.locateDevice": () => Effect.die(deferral),
  "internal.devices.locateSession": () => Effect.die(deferral),
  "internal.devices.readiness": () => Effect.die(deferral),
  "internal.devices.readinessIfSupported": () => Effect.die(deferral),
  "internal.devices.agentReadinessIfSupported": () => Effect.die(deferral),
  "internal.devices.currentReadiness": () => Effect.die(deferral),
  "internal.devices.upstream": () => Effect.die(deferral),
};

const threadsDeferrals = {
  "internal.workflows.activate": () => Effect.die(deferral),
  "internal.workflows.turn": () => Effect.die(deferral),
  "internal.workflows.changed": () => Effect.die(deferral),
  "internal.workflows.call": () => Effect.die(deferral),
  "internal.workflows.definitions": () => Effect.die(deferral),
  "internal.workflows.saveDefinition": () => Effect.die(deferral),
  "internal.workflows.deleteDefinition": () => Effect.die(deferral),
  "internal.workflows.journal": () => Effect.die(deferral),
  "internal.workflows.store": () => Effect.die(deferral),
  "internal.workflows.jobDone": () => Effect.die(deferral),
  "internal.workflows.watch": () => Stream.die(deferral),
  "internal.workflows.counts": () => Stream.die(deferral),
  "internal.workflows.run": () => Stream.die(deferral),
  "internal.mcpSessions.recordHtmlRender": () => Effect.die("Unknown request tag"),
  "internal.mcpSessions.takeHtmlRender": () => Effect.die("Unknown request tag"),
  "internal.mcpSessions.toolResultEpoch": () => Effect.die("Unknown request tag"),
  "internal.mcpSessions.recordToolResult": () => Effect.die("Unknown request tag"),
  "internal.orchestration.hostEvent": () => Effect.die(deferral),
  "internal.orchestration.begin": () => Effect.die(deferral),
  "internal.orchestration.instances": () => Effect.die(deferral),
  "internal.orchestration.stop": () => Effect.die(deferral),
  "internal.orchestration.call": () => Effect.die(deferral),
  "internal.orchestration.committed": () => Stream.die(deferral),
  "internal.orchestration.commandOutput": () => Stream.die(deferral),
  "internal.orchestration.promptSuggestion": () => Stream.die(deferral),
  "internal.orchestration.worktreeSetup": () => Stream.die(deferral),
  "internal.orchestration.acceptUrlAuthentication": () => Effect.die(deferral),
};

const authDeferrals = {
  "internal.auth.takeOver": () => Effect.die(deferral),
  "internal.auth.begin": () => Effect.die(deferral),
  "internal.auth.authenticate": () => Effect.die(deferral),
  "internal.auth.authenticateMcpClient": () => Effect.die(deferral),
  "internal.auth.awaitInvalidation": () => Effect.die(deferral),
  "internal.auth.connected": () => Stream.die(deferral),
  "internal.auth.changes": () => Stream.die(deferral),
  "internal.auth.listPairingLinks": () => Effect.die(deferral),
  "internal.auth.listSessions": () => Effect.die(deferral),
  "internal.auth.listClientSessions": () => Effect.die(deferral),
  "internal.auth.listConnectDevices": () => Effect.die(deferral),
  "internal.auth.createPairingLink": () => Effect.die(deferral),
  "internal.auth.issuePairingCredential": () => Effect.die(deferral),
  "internal.auth.issueStartupPairingCredential": () => Effect.die(deferral),
  "internal.auth.issueConnectCredential": () => Effect.die(deferral),
  "internal.auth.issueMcpClientSession": () => Effect.die(deferral),
  "internal.auth.consumeMcpApprovalCode": () => Effect.die(deferral),
  "internal.auth.revokeMcpClientToken": () => Effect.die(deferral),
  "internal.auth.otherSessionRevocationCount": () => Effect.die(deferral),
};

const SECRET = "sidecar-secret";
type Handlers<Group> = {
  readonly [Current in RpcGroup.Rpcs<Group> as Current["_tag"]]?: Rpc.ToHandlerFn<Current, never>;
};

/** An ortresd on a socket that answers `handlers` and hands everything else back. */
export const serveFake = Effect.fn("OrtresdInternalTestkit.serveFake")(function* (
  handlers: Handlers<typeof OrtresdInternal.OrtresdInternalRpcs>,
  threads: Handlers<typeof OrtresdThreadsRpcs> = {},
  auth: Handlers<typeof OrtresdAuthRpcs> = {},
) {
  let sockets = 0;
  const layerHandlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
    ...tableDeferrals,
    ...vcsDeferrals,
    ...handlers,
  });
  const layerThreads = OrtresdThreadsRpcs.toLayer({ ...threadsDeferrals, ...threads });
  const layerDevices = OrtresdDevicesRpcs.toLayer(devicesDeferrals);
  const layerAuth = OrtresdAuthRpcs.toLayer({ ...authDeferrals, ...auth });
  const services = yield* Layer.build(
    HttpRouter.serve(
      HttpRouter.add(
        "GET",
        "/internal",
        Effect.gen(function* () {
          const request = yield* HttpServerRequest.HttpServerRequest;
          if (request.headers["x-ortres-sidecar"] !== SECRET) {
            return yield* Effect.die("The request has no secret");
          }
          sockets += 1;
          return yield* yield* RpcServer.toHttpEffectWebsocket(OrtresdInternal.OrtresdServedRpcs);
        }).pipe(
          Effect.provide(
            Layer.mergeAll(
              layerHandlers,
              layerThreads,
              layerDevices,
              layerAuth,
              RpcSerialization.layerJson,
            ),
          ),
        ),
      ),
      { disableListenLog: true },
    ).pipe(Layer.provideMerge(NodeHttpServer.layerTest)),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return {
    environment: {
      ORTRES_ORTRESD_URL: `${origin.replace(/^http/, "ws")}/internal`,
      ORTRES_SIDECAR_SECRET: SECRET,
    },
    sockets: () => sockets,
  };
});
