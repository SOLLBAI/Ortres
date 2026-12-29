import {
  AuthClientMetadata,
  AuthClientSession,
  AuthConnectDevice,
  AuthEnvironmentScopes,
  AuthMcpClientAccess,
  AuthPairingCredentialResult,
  AuthPairingLink,
  AuthSessionId,
  ServerAuthSessionMethod,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { Rpc, RpcClient, RpcGroup } from "effect/rpc";

import {
  ServerAuthInvalidCredentialError,
  ServerAuthMcpApprovalCodeError,
  ServerAuthMissingCredentialError,
} from "../auth/EnvironmentAuth.ts";

/** What sign-in reads of a request. It holds the caller's credentials. */
const AuthRequest = Schema.Struct({
  method: Schema.String,
  url: Schema.String,
  originalUrl: Schema.String,
  protocol: Schema.optionalKey(Schema.Literals(["http", "https"])),
  headers: Schema.Record(Schema.String, Schema.String),
});

const CredentialRefusal = Schema.Union([
  ServerAuthMissingCredentialError,
  ServerAuthInvalidCredentialError,
]);

/** Who signs clients in: see OrtresdAuth.ts and ortresd's auth/owner.rs. */
export class OrtresdAuthRpcs extends RpcGroup.make(
  // Answered before this server builds its own sign-in. ortresd has written nothing by then.
  Rpc.make("internal.auth.takeOver", {
    payload: {
      databasePath: Schema.String,
      migrationHead: Schema.Int,
      /** Why this server keeps sign-in. ortresd refuses sign-ins until it knows the owner. */
      keepReason: Schema.NullOr(Schema.String),
    },
    success: Schema.Union([
      Schema.Struct({ owner: Schema.Literal("node"), reason: Schema.String }),
      Schema.Struct({ owner: Schema.Literal("ortresd") }),
    ]),
  }),
  // Confirms that answer: only then does ortresd write.
  Rpc.make("internal.auth.begin", {
    payload: {
      environmentId: Schema.String,
      mode: Schema.String,
      host: Schema.NullOr(Schema.String),
      port: Schema.Int,
      baseDir: Schema.String,
      stateDir: Schema.String,
      logsDir: Schema.String,
      secretsDir: Schema.String,
      settingsPath: Schema.String,
      hostedAppUrl: Schema.String,
      /** The hosted app that approves agents, which differs from `hostedAppUrl` in nightlies. */
      agentApprovalAppUrl: Schema.String,
      // Secrets of the desktop app that started this server: never log this payload.
      desktopBootstrapToken: Schema.NullOr(Schema.String),
      desktopBootstrapSecret: Schema.NullOr(Schema.String),
    },
    success: Schema.Null,
  }),
  // The rest is only for a server whose sign-in ortresd owns: see OrtresdSignIn.ts and ortresd's
  // auth/node_calls.rs. Payloads and answers hold credentials: never log one.
  Rpc.make("internal.auth.authenticate", {
    payload: { use: Schema.Literals(["http", "rpc", "media"]), request: AuthRequest },
    success: Schema.Struct({
      sessionId: AuthSessionId,
      subject: Schema.String,
      method: ServerAuthSessionMethod,
      scopes: AuthEnvironmentScopes,
      proofKeyThumbprint: Schema.optionalKey(Schema.String),
      expiresAt: Schema.DateTimeUtc,
    }),
    error: CredentialRefusal,
  }),
  Rpc.make("internal.auth.authenticateMcpClient", {
    payload: { request: AuthRequest },
    success: Schema.Struct({
      sessionId: AuthSessionId,
      label: Schema.String,
      access: AuthMcpClientAccess,
      peerLink: Schema.Boolean,
      linkExpiresAt: Schema.optionalKey(Schema.DateTimeUtc),
    }),
    error: CredentialRefusal,
  }),
  // Answers when the session no longer holds a socket open.
  Rpc.make("internal.auth.awaitInvalidation", {
    payload: { sessionId: AuthSessionId, proofKeyThumbprint: Schema.NullOr(Schema.String) },
    success: Schema.Null,
  }),
  // Counts a live socket on the session until the stream is left. Its one item says it is counted.
  Rpc.make("internal.auth.connected", {
    payload: { sessionId: AuthSessionId },
    success: Schema.Null,
    stream: true,
  }),
  // `ready` first, once no later change can be missed.
  Rpc.make("internal.auth.changes", {
    success: Schema.Union([
      Schema.Struct({ type: Schema.Literal("ready") }),
      Schema.Struct({ type: Schema.Literal("clientUpserted"), clientSession: AuthClientSession }),
      Schema.Struct({ type: Schema.Literal("clientRemoved"), sessionId: AuthSessionId }),
      Schema.Struct({ type: Schema.Literal("pairingLinkUpserted"), pairingLink: AuthPairingLink }),
      Schema.Struct({ type: Schema.Literal("pairingLinkRemoved"), id: Schema.String }),
      Schema.Struct({ type: Schema.Literal("connectDevicesChanged") }),
    ]),
    stream: true,
  }),
  Rpc.make("internal.auth.listPairingLinks", { success: Schema.Array(AuthPairingLink) }),
  Rpc.make("internal.auth.listSessions", { success: Schema.Array(AuthClientSession) }),
  Rpc.make("internal.auth.listClientSessions", {
    payload: { currentSessionId: AuthSessionId },
    success: Schema.Array(AuthClientSession),
  }),
  Rpc.make("internal.auth.listConnectDevices", { success: Schema.Array(AuthConnectDevice) }),
  Rpc.make("internal.auth.createPairingLink", {
    payload: {
      scopes: AuthEnvironmentScopes,
      label: Schema.NullOr(Schema.String),
      ttlMs: Schema.NullOr(Schema.Int),
    },
    success: Schema.Struct({
      id: Schema.String,
      credential: Schema.String,
      scopes: AuthEnvironmentScopes,
      subject: Schema.String,
      label: Schema.optionalKey(Schema.String),
      createdAt: Schema.DateTimeUtc,
      expiresAt: Schema.DateTimeUtc,
    }),
  }),
  // Always a code for a link of another environment.
  Rpc.make("internal.auth.issuePairingCredential", {
    payload: { label: Schema.NullOr(Schema.String), access: AuthMcpClientAccess },
    success: AuthPairingCredentialResult,
  }),
  Rpc.make("internal.auth.issueStartupPairingCredential", { success: AuthPairingCredentialResult }),
  Rpc.make("internal.auth.issueConnectCredential", {
    payload: { proofKeyThumbprint: Schema.String, requireApproval: Schema.Boolean },
    success: Schema.Struct({ credential: Schema.String, expiresAt: Schema.DateTimeUtc }),
  }),
  Rpc.make("internal.auth.issueMcpClientSession", {
    payload: {
      label: Schema.String,
      access: AuthMcpClientAccess,
      peerLink: Schema.Boolean,
      client: AuthClientMetadata,
      approvedAtRevocationCount: Schema.NullOr(Schema.Int),
    },
    success: Schema.Struct({
      sessionId: AuthSessionId,
      token: Schema.String,
      expiresAt: Schema.DateTimeUtc,
    }),
    error: ServerAuthInvalidCredentialError,
  }),
  Rpc.make("internal.auth.consumeMcpApprovalCode", {
    payload: { code: Schema.String, access: AuthMcpClientAccess, peerLink: Schema.Boolean },
    success: AuthMcpClientAccess,
    error: ServerAuthMcpApprovalCodeError,
  }),
  Rpc.make("internal.auth.revokeMcpClientToken", {
    payload: { token: Schema.String },
    success: Schema.Boolean,
  }),
  Rpc.make("internal.auth.otherSessionRevocationCount", { success: Schema.Int }),
  // Ortres Connect, which the owner of sign-in runs: see OrtresdConnect.ts and ortresd's
  // auth/connect_calls.rs. `localOrigin` is where the tunnel reaches this server.
  Rpc.make("internal.connect.start", {
    payload: { localOrigin: Schema.String },
    success: Schema.Null,
  }),
  // Gives the tunnel back, unless a server for the same link follows at once. Answers when done.
  Rpc.make("internal.connect.stop", { success: Schema.Null }),
  Rpc.make("internal.connect.inspectConnector", {
    success: Schema.NullOr(
      Schema.Struct({
        pid: Schema.Int,
        readyConnections: Schema.NullOr(Schema.Number),
        hostname: Schema.NullOr(Schema.String),
        origin: Schema.NullOr(Schema.String),
        protocol: Schema.NullOr(Schema.String),
      }),
    ),
  }),
  Rpc.make("internal.connect.tunnelConnected", { success: Schema.Null, stream: true }),
  // The link or its preferences changed, so the relay may miss agent activity.
  Rpc.make("internal.connect.catchUps", { success: Schema.Null, stream: true }),
) {}

const makeAuthCalls = RpcClient.make(OrtresdAuthRpcs);

/** Another part of the client in `OrtresdInternal`. */
export class OrtresdAuthCalls extends Context.Service<
  OrtresdAuthCalls,
  Effect.Success<typeof makeAuthCalls>
>()("ortres/ortresd/OrtresdAuthRpcs/OrtresdAuthCalls") {}
