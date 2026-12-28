import { OrchestratorMcpFailure, PeerLinkError, PeerLinkRequestError } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as HttpClient from "effect/http/HttpClient";
import * as RpcClientError from "effect/rpc/RpcClientError";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as McpInvocationContext from "../mcp/McpInvocationContext.ts";
import * as PeerLinkRequests from "../peer/PeerLinkRequests.ts";
import * as PeerLinks from "../peer/PeerLinks.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { wireInput } from "./OrtresdTables.ts";

/**
 * When ortresd started this server it is the one writer of the links and their secrets, and holds
 * the locks that let one answer end a link request. This server still reads the links itself, and
 * sends everything else there. The command line, which runs without ortresd, uses the plain layers.
 */

type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown>>>;

/** What ortresd asks of this server's settings and network stack, filled once they are built. */
const Collaborators = Context.Reference<{ handlers: Handlers | null }>(
  "ortres/ortresd/OrtresdPeerLinks/Collaborators",
  { defaultValue: () => ({ handlers: null }) },
);

const REQUESTS = ["peerLinksEnabled", "peerLinkProbeFailure"] as const;

export const makeHandlers = Effect.gen(function* () {
  const collaborators = yield* Collaborators;
  return Object.fromEntries(
    REQUESTS.map((tag) => [
      tag,
      (payload: unknown) =>
        Effect.suspend(() => {
          const handler = collaborators.handlers?.[tag];
          return handler === undefined
            ? Effect.die("Linked environments are not ready yet")
            : handler(payload);
        }),
    ]),
  ) as Handlers;
});

const decodeOrigin = Schema.decodeUnknownEffect(Schema.Struct({ origin: Schema.String }));

const makeCollaboratorHandlers = Effect.gen(function* () {
  const settings = yield* ServerSettings.ServerSettingsService;
  const { probe } = PeerLinks.makeProbe(yield* HttpClient.HttpClient);
  return {
    peerLinksEnabled: () =>
      settings.getSettings.pipe(
        Effect.map((current) => current.linkedEnvironmentsEnabled),
        Effect.orElseSucceed(() => false),
      ),
    // ortresd's own TLS stack has other names for a refused certificate or connection.
    peerLinkProbeFailure: (payload) =>
      decodeOrigin(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ origin }) =>
          probe(origin).pipe(
            Effect.as(null),
            Effect.catch(({ reason, message }) => Effect.succeed({ reason, message })),
          ),
        ),
      ),
  } satisfies Record<(typeof REQUESTS)[number], Handlers[string]>;
});

/** ortresd trusts only the certificate authorities it ships, so such a server keeps its links. */
const trustsOtherAuthorities = (env: NodeJS.ProcessEnv) =>
  Boolean(env.NODE_EXTRA_CA_CERTS) ||
  env.NODE_USE_SYSTEM_CA === "1" ||
  /--use-(system|openssl)-ca/.test(env.NODE_OPTIONS ?? "");

const ACTIVATE_RETRY = Duration.seconds(2);
/** Past ortresd's wait for this server's listen line. */
const DECISION_TIMEOUT = Duration.seconds(45);

/** Whether ortresd owns the links, once it said so. */
class LinkOwner extends Context.Service<
  LinkOwner,
  { readonly ortresdOwns: Effect.Effect<Option.Option<boolean>> }
>()("ortres/ortresd/OrtresdPeerLinks/LinkOwner") {}

/**
 * Asks ortresd to take over. Only its deferral leaves the links here, so anything else is asked
 * again.
 */
const activate = Effect.fn("OrtresdPeerLinks.activate")(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const { environmentId, label } = yield* (yield* ServerEnvironment.ServerEnvironment)
    .getDescriptor;
  const { secretsDir, settingsPath } = yield* ServerConfig.ServerConfig;
  const managedPolicy = (yield* ManagedPolicy.ManagedPolicy).summary !== undefined;
  while (true) {
    const exit = yield* Effect.exit(
      ortresd["internal.peerLinks.activate"]({
        environmentId,
        label,
        secretsDir,
        settingsPath,
        managedPolicy,
      }),
    );
    if (exit._tag === "Success") return true;
    if (OrtresdInternal.isDeferral(exit.cause)) return false;
    yield* Effect.logWarning("Could not hand the linked environments to ortresd", {
      cause: exit.cause,
    });
    yield* Effect.sleep(ACTIVATE_RETRY);
  }
});

export const makeLayerOwner = (env: NodeJS.ProcessEnv) =>
  Layer.effect(
    LinkOwner,
    Effect.gen(function* () {
      // Built once the database is migrated, which ortresd's first look at it relies on.
      yield* SqlClient.SqlClient;
      const owned = yield* Deferred.make<boolean>();
      const collaborators = yield* Collaborators;
      collaborators.handlers = yield* makeCollaboratorHandlers;
      yield* trustsOtherAuthorities(env)
        ? Deferred.succeed(owned, false)
        : activate().pipe(
            Effect.flatMap((owns) => Deferred.succeed(owned, owns)),
            Effect.forkScoped,
          );
      return LinkOwner.of({
        ortresdOwns: Deferred.await(owned).pipe(Effect.timeoutOption(DECISION_TIMEOUT)),
      });
    }),
  );

const isUnanswered = Schema.is(RpcClientError.RpcClientError);

/** `there` when ortresd owns the links, `here` when they stayed; `failure` when neither is known. */
const makeByOwner = Effect.map(
  LinkOwner,
  ({ ortresdOwns }) =>
    <Failure>(failure: (cause?: unknown) => Failure) =>
    <A, E>(
      there: Effect.Effect<A, E | RpcClientError.RpcClientError>,
      here: Effect.Effect<A, E>,
    ): Effect.Effect<A, E | Failure> =>
      Effect.flatMap(
        ortresdOwns,
        Option.match({
          onNone: (): Effect.Effect<A, E | Failure> => Effect.fail(failure()),
          onSome: (owns): Effect.Effect<A, E | Failure> =>
            owns
              ? there.pipe(
                  Effect.mapError((error) => (isUnanswered(error) ? failure(error) : (error as E))),
                )
              : here,
        }),
      ),
);

const UNCONFIRMED =
  "Linked environments did not answer here. Check the list of links before trying again.";

/** `PeerLinks` over the one that reads and writes here. */
export const layerLinksOver = <E, R>(local: Layer.Layer<PeerLinks.PeerLinks, E, R>) =>
  Layer.effect(
    PeerLinks.PeerLinks,
    Effect.gen(function* () {
      const here = yield* PeerLinks.PeerLinks;
      const ortresd = yield* OrtresdInternal.OrtresdInternal;
      const byOwner = (yield* makeByOwner)(
        (cause) =>
          new PeerLinkError({
            reason: "storage",
            message: UNCONFIRMED,
            ...(cause === undefined ? {} : { cause }),
          }),
      );
      return PeerLinks.PeerLinks.of({
        enabled: here.enabled,
        names: here.names,
        get: here.get,
        // Only the command line calls it, on the plain layer.
        linkUnlessLinked: Effect.fn("OrtresdPeerLinks.linkUnlessLinked")(() =>
          Effect.die("linkUnlessLinked is the command line's"),
        ),
        list: byOwner(
          ortresd["internal.peerLinks.list"]({}).pipe(Effect.map(({ links }) => links)),
          here.list,
        ),
        link: Effect.fn("OrtresdPeerLinks.link")((input) =>
          byOwner(ortresd["internal.peerLinks.link"](input), here.link(input)),
        ),
        unlink: Effect.fn("OrtresdPeerLinks.unlink")((environmentId) =>
          byOwner(
            ortresd["internal.peerLinks.unlink"]({ environmentId }),
            here.unlink(environmentId),
          ),
        ),
        resolve: Effect.fn("OrtresdPeerLinks.resolve")((environmentId) =>
          byOwner(
            ortresd["internal.peerLinks.resolve"]({ environmentId }),
            here.resolve(environmentId),
          ),
        ),
        recordOutcome: Effect.fn("OrtresdPeerLinks.recordOutcome")((environmentId, { error }) =>
          byOwner(
            ortresd["internal.peerLinks.recordOutcome"]({ environmentId, error }),
            here.recordOutcome(environmentId, { error }).pipe(Effect.as(null)),
          ).pipe(Effect.asVoid, Effect.ignoreCause({ log: true })),
        ),
        recordExpiry: Effect.fn("OrtresdPeerLinks.recordExpiry")((environmentId, expiresAt) =>
          byOwner(
            ortresd["internal.peerLinks.recordExpiry"]({ environmentId, expiresAt }),
            here.recordExpiry(environmentId, expiresAt).pipe(Effect.as(null)),
          ).pipe(Effect.asVoid, Effect.ignoreCause({ log: true })),
        ),
      });
    }),
  ).pipe(Layer.provide(local));

/** `PeerLinkRequests` over the one that holds its locks here. */
export const layerRequestsOver = <E, R>(
  local: Layer.Layer<PeerLinkRequests.PeerLinkRequests, E, R>,
) =>
  Layer.effect(
    PeerLinkRequests.PeerLinkRequests,
    Effect.gen(function* () {
      const here = yield* PeerLinkRequests.PeerLinkRequests;
      const ortresd = yield* OrtresdInternal.OrtresdInternal;
      const makeOwner = yield* makeByOwner;
      const request = makeOwner(
        () => new OrchestratorMcpFailure({ code: "orchestration_error", message: UNCONFIRMED }),
      );
      const answer = makeOwner(
        (cause) =>
          new PeerLinkRequestError({
            reason: "record_failed",
            ...(cause === undefined ? {} : { cause }),
          }),
      );
      return PeerLinkRequests.PeerLinkRequests.of({
        request: Effect.fn("OrtresdPeerLinks.request")(function* (scope, input) {
          const { thread, requestNamespace } = yield* McpInvocationContext.requireThreadScope(
            scope,
            "t3_environment_link",
          );
          const { threadId, providerInstanceId } = thread;
          return yield* request(
            ortresd["internal.peerLinks.request"]({
              asker: { threadId, providerInstanceId, requestNamespace },
              input: wireInput(input),
            }),
            here.request(scope, input),
          );
        }),
        answer: Effect.fn("OrtresdPeerLinks.answer")((input) =>
          answer(
            ortresd["internal.peerLinks.answerRequest"](input).pipe(Effect.asVoid),
            here.answer(input),
          ),
        ),
      });
    }),
  ).pipe(Layer.provide(local));

const layerSharedOwner = makeLayerOwner(process.env).pipe(
  Layer.provide(OrtresdInternal.layerFromConfig),
);
const layerBehindOrtresd = Layer.merge(layerSharedOwner, OrtresdInternal.layerFromConfig);

/** `PeerLinks`, kept by ortresd when it started this server. */
export const layerPeerLinks = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => PeerLinks.layer,
      onSome: () => layerLinksOver(PeerLinks.layer).pipe(Layer.provide(layerBehindOrtresd)),
    }),
  ),
);

/** `PeerLinkRequests`, kept by ortresd when it started this server. */
export const layerPeerLinkRequests = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => PeerLinkRequests.layer,
      onSome: () =>
        layerRequestsOver(PeerLinkRequests.layer).pipe(Layer.provide(layerBehindOrtresd)),
    }),
  ),
);
