import type { AuthClientMetadata, AuthSessionId } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import type { HttpServerRequest } from "effect/http";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import * as EnvironmentAuthPolicy from "../auth/EnvironmentAuthPolicy.ts";
import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";
import { OrtresdAuthCalls } from "./OrtresdAuthRpcs.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

const ANSWER_TIMEOUT = "10 seconds";

/** What sign-in reads of a request: Rust's `EnvironmentAuth` and `request_url`. */
const REQUEST_HEADERS = [
  "authorization",
  "cookie",
  "dpop",
  "host",
  "origin",
  "sec-fetch-site",
  "x-forwarded-host",
  "x-forwarded-proto",
] as const;

const isRefusal = Schema.is(
  Schema.Union([
    EnvironmentAuth.ServerAuthMissingCredentialError,
    EnvironmentAuth.ServerAuthInvalidCredentialError,
    EnvironmentAuth.ServerAuthMcpApprovalCodeError,
  ]),
);
type Refusal =
  | EnvironmentAuth.ServerAuthMissingCredentialError
  | EnvironmentAuth.ServerAuthInvalidCredentialError
  | EnvironmentAuth.ServerAuthMcpApprovalCodeError;

/** Its cause is this fixed text: that of a lost or malformed answer can quote a credential. */
const noAnswer = () => new Error("ortresd gave no usable answer about sign-in.");

/**
 * The answer or refusal of ortresd. Everything else, a lost connection too, fails with `failed`,
 * and nothing is asked again: the call may have changed something.
 */
const answerOf = <A, E, F>(
  call: Effect.Effect<A, E>,
  failed: (input: { readonly cause: Error }) => F,
): Effect.Effect<A, Extract<E, Refusal> | F> =>
  call.pipe(
    Effect.catchCause((cause) => {
      if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt;
      const error = Option.getOrUndefined(Cause.findErrorOption(cause));
      return Effect.fail(
        isRefusal(error) ? (error as Extract<E, Refusal>) : failed({ cause: noAnswer() }),
      );
    }),
  );

const ask = <A, E, F>(call: Effect.Effect<A, E>, failed: (input: { readonly cause: Error }) => F) =>
  answerOf(Effect.timeout(call, ANSWER_TIMEOUT), failed);

// ortresd cannot read a lone surrogate, and one unreadable frame fails every call under way.
const wellFormedClient = (client: AuthClientMetadata): AuthClientMetadata => ({
  deviceType: client.deviceType,
  ...(client.label === undefined ? {} : { label: client.label.toWellFormed() }),
  ...(client.ipAddress === undefined ? {} : { ipAddress: client.ipAddress.toWellFormed() }),
  ...(client.userAgent === undefined ? {} : { userAgent: client.userAgent.toWellFormed() }),
  ...(client.os === undefined ? {} : { os: client.os.toWellFormed() }),
  ...(client.browser === undefined ? {} : { browser: client.browser.toWellFormed() }),
});

const requestOf = (request: HttpServerRequest.HttpServerRequest) => ({
  method: request.method,
  url: request.url.toWellFormed(),
  originalUrl: request.originalUrl.toWellFormed(),
  ...(request.protocol === undefined ? {} : { protocol: request.protocol }),
  headers: Object.fromEntries(
    REQUEST_HEADERS.flatMap((name) => {
      const value = request.headers[name];
      return value === undefined ? [] : [[name, value.toWellFormed()]];
    }),
  ),
});

/** ortresd answers the routes that need it, or its own sign-in uses it. */
const dies = (what: string) => () =>
  Effect.die(`${what} was called in this server, but ortresd owns sign-in`);

const makeEnvironmentAuth = Effect.gen(function* () {
  const ortresd = yield* OrtresdAuthCalls;
  const policy = yield* EnvironmentAuthPolicy.EnvironmentAuthPolicy;

  const authenticate = (
    use: "http" | "rpc" | "media",
    request: HttpServerRequest.HttpServerRequest,
  ) =>
    ask(
      ortresd["internal.auth.authenticate"]({ use, request: requestOf(request) }),
      (input) => new EnvironmentAuth.ServerAuthSessionCredentialValidationError(input),
    );
  const pairingLinkFailed = (input: { readonly cause: Error }) =>
    new EnvironmentAuth.ServerAuthPairingLinkCreationError(input);
  const issueStartupPairingCredential = () =>
    ask(ortresd["internal.auth.issueStartupPairingCredential"](), pairingLinkFailed);

  return EnvironmentAuth.EnvironmentAuth.of({
    getDescriptor: policy.getDescriptor,
    authenticateHttpRequest: Effect.fn("OrtresdSignIn.authenticateHttpRequest")((request) =>
      authenticate("http", request),
    ),
    authenticateWebSocketUpgrade: Effect.fn("OrtresdSignIn.authenticateWebSocketUpgrade")(
      (request, use) => authenticate(use, request),
    ),
    authenticateMcpClient: Effect.fn("OrtresdSignIn.authenticateMcpClient")((request) =>
      ask(
        ortresd["internal.auth.authenticateMcpClient"]({ request: requestOf(request) }),
        (input) => new EnvironmentAuth.ServerAuthSessionCredentialValidationError(input),
      ),
    ),
    listPairingLinks: Effect.fn("OrtresdSignIn.listPairingLinks")((input) =>
      input?.excludeSubjects === undefined
        ? ask(
            ortresd["internal.auth.listPairingLinks"](),
            (failure) => new EnvironmentAuth.ServerAuthPairingLinksListError(failure),
          )
        : dies("EnvironmentAuth.listPairingLinks with excludeSubjects")(),
    ),
    listSessions: Effect.fn("OrtresdSignIn.listSessions")(() =>
      ask(
        ortresd["internal.auth.listSessions"](),
        (input) => new EnvironmentAuth.ServerAuthSessionsListError(input),
      ),
    ),
    listClientSessions: Effect.fn("OrtresdSignIn.listClientSessions")((currentSessionId) =>
      ask(
        ortresd["internal.auth.listClientSessions"]({ currentSessionId }),
        (input) => new EnvironmentAuth.ServerAuthSessionsListError(input),
      ),
    ),
    listConnectDevices: Effect.fn("OrtresdSignIn.listConnectDevices")(() =>
      ask(
        ortresd["internal.auth.listConnectDevices"](),
        (input) => new EnvironmentAuth.ServerAuthConnectDevicesError(input),
      ),
    ),
    createPairingLink: Effect.fn("OrtresdSignIn.createPairingLink")((input) => {
      const { scopes, label, ttl, ...others } = input ?? {};
      // Dropping one of the others could hand out a wider credential than was asked for.
      if (scopes === undefined || Object.values(others).some((value) => value !== undefined)) {
        return dies("EnvironmentAuth.createPairingLink with these options")();
      }
      return ask(
        ortresd["internal.auth.createPairingLink"]({
          scopes,
          label: label?.toWellFormed() ?? null,
          ttlMs: ttl === undefined ? null : Duration.toMillis(ttl),
        }),
        pairingLinkFailed,
      );
    }),
    issuePairingCredential: Effect.fn("OrtresdSignIn.issuePairingCredential")((input) =>
      input?.purpose === "peer-link" && input.scopes === undefined
        ? ask(
            ortresd["internal.auth.issuePairingCredential"]({
              label: input.label?.toWellFormed() ?? null,
              access: input.access,
            }),
            pairingLinkFailed,
          )
        : dies("EnvironmentAuth.issuePairingCredential for a client")(),
    ),
    issueStartupPairingCredential,
    issueStartupPairingUrl: Effect.fn("OrtresdSignIn.issueStartupPairingUrl")((baseUrl) =>
      issueStartupPairingCredential().pipe(
        Effect.map((issued) => EnvironmentAuth.startupPairingUrl(baseUrl, issued.credential)),
      ),
    ),
    issueConnectCredential: Effect.fn("OrtresdSignIn.issueConnectCredential")((input) =>
      ask(ortresd["internal.auth.issueConnectCredential"](input), pairingLinkFailed),
    ),
    issueMcpClientSession: Effect.fn("OrtresdSignIn.issueMcpClientSession")((input) =>
      ask(
        ortresd["internal.auth.issueMcpClientSession"]({
          label: input.label.toWellFormed(),
          access: input.access,
          peerLink: input.peerLink,
          client: wellFormedClient(input.client),
          approvedAtRevocationCount: input.approvedAtRevocationCount ?? null,
        }),
        (failure) => new EnvironmentAuth.ServerAuthSessionTokenIssueError(failure),
      ),
    ),
    consumeMcpApprovalCode: Effect.fn("OrtresdSignIn.consumeMcpApprovalCode")(
      (code, access, peerLink) =>
        ask(
          ortresd["internal.auth.consumeMcpApprovalCode"]({
            code: code.toWellFormed(),
            access,
            peerLink: peerLink === true,
          }),
          (input) => new EnvironmentAuth.ServerAuthBootstrapCredentialValidationError(input),
        ),
    ),
    revokeMcpClientToken: Effect.fn("OrtresdSignIn.revokeMcpClientToken")((token) =>
      ask(
        ortresd["internal.auth.revokeMcpClientToken"]({ token: token.toWellFormed() }),
        (input) => new EnvironmentAuth.ServerAuthSessionRevocationError(input),
      ),
    ),
    otherSessionRevocationCount: ask(
      ortresd["internal.auth.otherSessionRevocationCount"](),
      noAnswer,
    ).pipe(
      // No run has this count, so the session that names it is refused.
      Effect.orElseSucceed(() => Number.MAX_SAFE_INTEGER),
    ),
    getSessionState: dies("EnvironmentAuth.getSessionState"),
    createBrowserSession: dies("EnvironmentAuth.createBrowserSession"),
    exchangeBootstrapCredentialForAccessToken: dies(
      "EnvironmentAuth.exchangeBootstrapCredentialForAccessToken",
    ),
    renewAccessToken: dies("EnvironmentAuth.renewAccessToken"),
    approveConnectDevice: dies("EnvironmentAuth.approveConnectDevice"),
    connectRequestsShowingCode: dies("EnvironmentAuth.connectRequestsShowingCode"),
    connectDevicesShowingCode: dies("EnvironmentAuth.connectDevicesShowingCode"),
    revokeConnectDevice: dies("EnvironmentAuth.revokeConnectDevice"),
    revokePairingLink: dies("EnvironmentAuth.revokePairingLink"),
    issueSession: dies("EnvironmentAuth.issueSession"),
    revokeSession: dies("EnvironmentAuth.revokeSession"),
    revokeClient: dies("EnvironmentAuth.revokeClient"),
    revokeClientSession: dies("EnvironmentAuth.revokeClientSession"),
    revokeOtherClientSessions: dies("EnvironmentAuth.revokeOtherClientSessions"),
    issueWebSocketTicket: dies("EnvironmentAuth.issueWebSocketTicket"),
  });
});

const makeSessionStore = Effect.fnUntraced(function* (
  changes: Stream.Stream<SessionStore.SessionCredentialChange>,
) {
  const ortresd = yield* OrtresdAuthCalls;
  const policy = yield* EnvironmentAuthPolicy.EnvironmentAuthPolicy;
  const { sessionCookieName } = yield* policy.getDescriptor();
  const scope = yield* Effect.scope;
  const sockets = new Map<AuthSessionId, Array<Fiber.Fiber<void>>>();

  return SessionStore.SessionStore.of({
    cookieName: sessionCookieName,
    legacyCookieName: undefined,
    streamChanges: changes,
    listActive: Effect.fn("OrtresdSignIn.listActive")(() =>
      ask(
        ortresd["internal.auth.listSessions"](),
        (input) => new SessionStore.ActiveSessionsListError(input),
      ),
    ),
    // A lost connection ends the wait too: a revocation could no longer reach this server.
    awaitInvalidation: Effect.fn("OrtresdSignIn.awaitInvalidation")(
      (sessionId, proofKeyThumbprint) =>
        answerOf(
          ortresd["internal.auth.awaitInvalidation"]({
            sessionId,
            proofKeyThumbprint: proofKeyThumbprint ?? null,
          }),
          ({ cause }) => new SessionStore.SessionCredentialVerificationError({ sessionId, cause }),
        ).pipe(Effect.asVoid),
    ),
    // ortresd counts the socket for as long as this stream is open, so none outlives the process.
    markConnected: Effect.fn("OrtresdSignIn.markConnected")(function* (sessionId) {
      const counted = yield* Deferred.make<void>();
      const fiber = yield* ortresd["internal.auth.connected"]({ sessionId }).pipe(
        Stream.runForEach(() => Deferred.succeed(counted, undefined)),
        Effect.ignoreCause,
        Effect.ensuring(Deferred.succeed(counted, undefined)),
        Effect.interruptible,
        Effect.forkIn(scope),
      );
      sockets.set(sessionId, [...(sockets.get(sessionId) ?? []), fiber]);
      yield* Deferred.await(counted).pipe(Effect.timeoutOption(ANSWER_TIMEOUT));
    }),
    markDisconnected: Effect.fn("OrtresdSignIn.markDisconnected")(function* (sessionId) {
      const [fiber, ...others] = sockets.get(sessionId) ?? [];
      if (others.length === 0) sockets.delete(sessionId);
      else sockets.set(sessionId, others);
      if (fiber !== undefined) yield* Fiber.interrupt(fiber);
    }),
    issue: dies("SessionStore.issue"),
    renew: dies("SessionStore.renew"),
    verify: dies("SessionStore.verify"),
    extend: dies("SessionStore.extend"),
    issueWebSocketToken: dies("SessionStore.issueWebSocketToken"),
    verifyWebSocketToken: dies("SessionStore.verifyWebSocketToken"),
    revoke: dies("SessionStore.revoke"),
    revokeAllExcept: dies("SessionStore.revokeAllExcept"),
    proofKeyThumbprintOf: dies("SessionStore.proofKeyThumbprintOf"),
    revokeByProofKey: dies("SessionStore.revokeByProofKey"),
  });
});

const makePairingGrantStore = (
  changes: Stream.Stream<PairingGrantStore.BootstrapCredentialChange>,
) =>
  PairingGrantStore.PairingGrantStore.of({
    streamChanges: changes,
    issueOneTimeToken: dies("PairingGrantStore.issueOneTimeToken"),
    findPendingConnect: dies("PairingGrantStore.findPendingConnect"),
    recordConnectRequestClient: dies("PairingGrantStore.recordConnectRequestClient"),
    approveConnectRequest: dies("PairingGrantStore.approveConnectRequest"),
    isConnectDeviceTrusted: dies("PairingGrantStore.isConnectDeviceTrusted"),
    trustConnectDevice: dies("PairingGrantStore.trustConnectDevice"),
    listConnectDevices: dies("PairingGrantStore.listConnectDevices"),
    revokeConnectDevice: dies("PairingGrantStore.revokeConnectDevice"),
    revokeConnectDevicesExcept: dies("PairingGrantStore.revokeConnectDevicesExcept"),
    listActive: dies("PairingGrantStore.listActive"),
    revoke: dies("PairingGrantStore.revoke"),
    consume: dies("PairingGrantStore.consume"),
  });

/** The changes of both stores, followed once for this whole server. */
const followChanges = Effect.gen(function* () {
  const ortresd = yield* OrtresdAuthCalls;
  const sessions = yield* PubSub.unbounded<SessionStore.SessionCredentialChange>();
  const pairingLinks = yield* PubSub.unbounded<PairingGrantStore.BootstrapCredentialChange>();
  yield* ortresd["internal.auth.changes"]().pipe(
    Stream.runForEach((change) => {
      switch (change.type) {
        case "clientUpserted":
        case "clientRemoved":
          return PubSub.publish(sessions, change);
        case "ready":
          // Changes were missed while nothing was followed. This one makes readers read it all.
          return PubSub.publish(pairingLinks, { type: "connectDevicesChanged" });
        default:
          return PubSub.publish(pairingLinks, change);
      }
    }),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : Effect.logWarning("Lost the sign-in changes of ortresd, so asking for them again"),
    ),
    Effect.andThen(Effect.sleep("1 second")),
    Effect.forever,
    Effect.forkScoped,
  );
  return {
    sessions: Stream.fromPubSub(sessions),
    pairingLinks: Stream.fromPubSub(pairingLinks),
  };
});

const layerStores = Layer.unwrap(
  Effect.map(followChanges, (changes) =>
    Layer.merge(
      Layer.effect(SessionStore.SessionStore, makeSessionStore(changes.sessions)),
      Layer.succeed(
        PairingGrantStore.PairingGrantStore,
        makePairingGrantStore(changes.pairingLinks),
      ),
    ),
  ),
);

/**
 * Sign-in for what is left in this server while ortresd owns it (auth/node_calls.rs): it asks for
 * each check and change, and keeps no copy. Without a usable answer the client is refused.
 */
export const layer = Layer.effect(EnvironmentAuth.EnvironmentAuth, makeEnvironmentAuth).pipe(
  Layer.provideMerge(layerStores),
  Layer.provideMerge(EnvironmentAuthPolicy.layer),
  Layer.provide(OrtresdInternal.layerFromConfig),
);
