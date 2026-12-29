import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import {
  AcpRegistryAuthHost,
  acpRegistryAgentKey,
  acpRegistryCredentialBinding,
} from "@ortres/provider-acp-registry/server";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import { ProviderSetupError, type ProviderInstanceId } from "@ortres/contracts";
import { CursorAuthHost } from "@ortres/provider-cursor/server/CursorAuthHost";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SecureRandom from "effect/crypto/SecureRandom";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import {
  CodexChatGptAuthHost,
  codexChatGptConnection,
  type CodexChatGptAccess,
  type CodexChatGptAuth,
} from "../provider/CodexChatGptAuthHost.ts";
import { AntigravityAuthHost } from "../provider/AntigravityAuthHost.ts";
import * as ProviderCredentialStore from "../provider/ProviderCredentialStore.ts";
import { wireEnvironment } from "./OrtresdAcpSessions.ts";
import { makeAntigravityHost } from "./OrtresdAntigravityAuth.ts";
import * as OrtresdCursorAuth from "./OrtresdCursorAuth.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as Keeper from "./OrtresdProviderAuthKeeper.ts";

/** Here while ortresd keeps sign-ins whose sessions this server runs. */
export class OrtresdProviderAuth extends Context.Service<
  OrtresdProviderAuth,
  { readonly attach: (owner: Keeper.SessionOwner) => Effect.Effect<void> }
>()("ortres/ortresd/OrtresdProviderAuth") {}

const ENDED: ReadonlySet<string> = new Set(["idle", "succeeded", "failed", "cancelled"]);

interface ChatGptKeeper {
  readonly accessFor: <R>(
    profileKey: string,
    inThisProcess: Effect.Effect<CodexChatGptAccess, ProviderSetupError, R>,
  ) => Effect.Effect<CodexChatGptAccess, ProviderSetupError, R>;
}

const make = Effect.gen(function* () {
  const services: Keeper.KeeperServices = {
    client: yield* OrtresdInternal.OrtresdInternal,
    random: yield* SecureRandom.SecureRandom,
    owner: yield* Deferred.make<Keeper.SessionOwner>(),
  };
  const { client } = services;

  const makeAcp: AcpRegistryAuthHost["Service"]["make"] = Effect.fn("OrtresdProviderAuth.make")(
    function* (options, inProcess) {
      const { instanceId, settings, cwd } = options;
      const environment = wireEnvironment(options.environment);
      const catalog = yield* AcpRegistrySupport.AcpRegistryCatalog;
      const coordinator = Option.getOrUndefined(
        yield* Effect.serviceOption(AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator),
      );
      const agentKey = acpRegistryAgentKey(options);
      const { controller } = yield* Keeper.keep(services, {
        instanceId,
        credentialBinding: acpRegistryCredentialBinding(agentKey),
        register: (registrationId) =>
          client["internal.providerAuth.register"]({
            registrationId,
            instanceId,
            settings,
            cwd,
            environment,
          }),
        agents: {
          onChanged: options.onChanged,
          inspect: catalog.inspect(settings, environment),
          resolve: catalog.resolve(settings, cwd, environment),
          foreground: (turn) => coordinator?.withForegroundStartup(agentKey, turn) ?? turn,
          probe: (turn) =>
            coordinator?.runBackgroundProbe(agentKey, turn).pipe(Effect.asVoid) ?? turn,
        },
        inProcess,
        controllerOf: (auth) => auth,
      });
      return controller;
    },
  );

  /** The keeper of each managed Codex instance, for the token requests of its sessions. */
  const chatGpt = new Map<ProviderInstanceId, { readonly accessFor: ChatGptKeeper["accessFor"] }>();

  const makeChatGpt: CodexChatGptAuthHost["Service"]["make"] = Effect.fn(
    "OrtresdProviderAuth.makeChatGpt",
  )(function* (options, inProcess) {
    const { instanceId, defaultReturnUrl } = options;
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    const secretsDirectory = secrets.directory;
    // Records that are not in files cannot be shared.
    if (secretsDirectory === undefined) return codexChatGptConnection(yield* inProcess);
    const environment = yield* ServerEnvironment.ServerEnvironmentIdentity;
    const environmentId = yield* environment.getEnvironmentId;
    const { binding } = yield* ProviderCredentialStore.make("codex-chatgpt", instanceId);
    const context =
      yield* Effect.context<Exclude<Effect.Services<typeof inProcess>, Scope.Scope>>();
    /** The records, read or changed by this process for one request. */
    const here = <A>(use: (auth: CodexChatGptAuth) => Effect.Effect<A, ProviderSetupError>) =>
      Effect.scoped(Effect.flatMap(inProcess, use)).pipe(Effect.provide(context));

    const keeper = yield* Keeper.keep(services, {
      instanceId,
      credentialBinding: binding,
      register: (registrationId) =>
        client["internal.providerAuth.registerChatGpt"]({
          registrationId,
          instanceId,
          secretsDirectory,
          environmentId,
          defaultReturnUrl,
        }),
      inProcess,
      controllerOf: (auth) => auth.controller,
    });

    /**
     * Without ortresd's answer this process uses the records itself, under the lock they share: a
     * renewal that ortresd still makes comes first, and its token is read. The cause is dropped:
     * nothing promises that it does not quote the answer, which holds a token.
     */
    const ask = <A, E>(
      send: (registrationId: string) => Effect.Effect<A, E>,
      use: (auth: CodexChatGptAuth) => Effect.Effect<A, ProviderSetupError>,
    ): Effect.Effect<A, ProviderSetupError> =>
      Effect.flatMap(keeper.settled, (current) =>
        current._tag === "InProcess"
          ? use(current.auth)
          : send(current.registrationId).pipe(
              Effect.raceFirst(Deferred.await(current.lost)),
              Effect.catchCause((cause) => {
                if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
                const error = Cause.squash(cause);
                return Keeper.isSetupError(error) ? Effect.fail(error) : here(use);
              }),
            ),
      );
    const connection = {
      read: ask(
        (registrationId) => client["internal.providerAuth.chatGptProfile"]({ registrationId }),
        (auth) => Effect.map(codexChatGptConnection(auth).read, Option.getOrNull),
      ).pipe(Effect.map(Option.fromNullOr)),
      access: ask(
        (registrationId) => client["internal.providerAuth.chatGptAccess"]({ registrationId }),
        (auth) => codexChatGptConnection(auth).access,
      ),
    };

    const accessFor: ChatGptKeeper["accessFor"] = (profileKey, inThisProcess) =>
      Effect.flatMap(keeper.settled, (current) =>
        current._tag === "InProcess"
          ? inThisProcess
          : client["internal.providerAuth.chatGptAccess"]({
              registrationId: current.registrationId,
              profileKey,
            }).pipe(
              Effect.raceFirst(Deferred.await(current.lost)),
              Effect.catchCause((cause) => {
                if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
                const error = Cause.squash(cause);
                return Keeper.isSetupError(error) ? Effect.fail(error) : inThisProcess;
              }),
            ),
      );
    const entry = { accessFor };
    yield* Effect.acquireRelease(
      Effect.sync(() => chatGpt.set(instanceId, entry)),
      () =>
        Effect.sync(() => {
          // While an instance is made again, the new one can be there already.
          if (chatGpt.get(instanceId) === entry) chatGpt.delete(instanceId);
        }),
    );

    const controller: ProviderAuthController = {
      ...keeper.controller,
      removeMethod: (methodId) =>
        keeper.call(
          "removeMethod",
          client["internal.providerAuth.removeMethod"]({
            ownerSessionId: "",
            input: { instanceId, methodId },
          }),
          (auth) => auth.removeMethod!(methodId),
        ),
      // It only reads, and its answer holds an ID token, which stays off the link.
      reconnectProfile: (methodId) => here((auth) => auth.controller.reconnectProfile(methodId)),
      importProfile: (profile, stopSessions) => {
        const change = (auth: CodexChatGptAuth) =>
          auth.controller.importProfile(profile, keeper.stopAll(stopSessions));
        return Effect.flatMap(keeper.settled, (current) =>
          current._tag === "InProcess"
            ? change(current.auth)
            : // The profile holds a refresh token, which stays off the link.
              keeper
                .changeHere("import", here(change))
                .pipe(Effect.tap(() => keeper.controller.refreshMethods)),
        );
      },
      // A state can come before the release that lets sessions in again. Whoever sees that a change
      // ended may start one.
      subscribe: (ownerSessionId) =>
        keeper.controller
          .subscribe(ownerSessionId)
          .pipe(
            Stream.switchMap((state) =>
              ENDED.has(state.phase)
                ? Stream.fromEffect(Effect.as(keeper.opened, state))
                : Stream.succeed(state),
            ),
          ),
    };
    return { controller, ...connection };
  });

  return Context.make(AcpRegistryAuthHost, { make: makeAcp }).pipe(
    Context.add(CursorAuthHost, { make: OrtresdCursorAuth.make(services) }),
    Context.add(CodexChatGptAuthHost, {
      make: makeChatGpt,
      accessFor: ({ instanceId, profileKey }, inThisProcess) =>
        Effect.suspend(
          () => chatGpt.get(instanceId)?.accessFor(profileKey, inThisProcess) ?? inThisProcess,
        ),
    }),
    Context.add(AntigravityAuthHost, makeAntigravityHost(services)),
    Context.add(OrtresdProviderAuth, {
      attach: (sessions) => Deferred.succeed(services.owner, sessions).pipe(Effect.asVoid),
    }),
  );
});

export const layer = Layer.effectContext(make);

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
