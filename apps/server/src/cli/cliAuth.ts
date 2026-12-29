// @effect-diagnostics nodeBuiltinImport:off - The ownership lock is a native SQLite handle, and Node's own HTTP client uses no proxy and sends no browser headers.
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import {
  AuthClientMetadata,
  AuthClientSession,
  AuthConnectDevice,
  type AuthEnvironmentScope,
  AuthEnvironmentScopes,
  AuthPairingLink,
  AuthSessionId,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import { AUTH_LOCK_FILE } from "../cloud/serviceProtocol.ts";
import * as ServerConfig from "../config.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ManagedLimits from "../policy/managedLimits.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import { isProcessAlive } from "../serverRuntimeState.ts";

/** Where ortresd leaves the port and this run's secret (cli_channel.rs). */
const CHANNEL_FILE = "ortresd-cli.bin";
const CHANNEL_PATH = "/internal/cli";
const REQUEST_TIMEOUT = Duration.seconds(30);
// A server that starts or stops holds the lock for a moment before or after it answers.
const SETTLE_RETRY = Duration.millis(100);
const SETTLE_ATTEMPTS = 100;

export class CliAuthLockError extends Schema.TaggedError<CliAuthLockError>()("CliAuthLockError", {
  lockPath: Schema.String,
  cause: Schema.Defect(),
}) {
  override get message(): string {
    return `Could not check which process signs clients in (${this.lockPath}), so nothing was changed.`;
  }
}

export class CliAuthUnsettledError extends Schema.TaggedError<CliAuthUnsettledError>()(
  "CliAuthUnsettledError",
  { lockPath: Schema.String },
) {
  override get message(): string {
    return `An Ortres server signs clients in but does not answer this command, so nothing was changed. Retry, or restart the server and retry. The lock is ${this.lockPath}; do not delete it.`;
  }
}

export class CliAuthNoReplyError extends Schema.TaggedError<CliAuthNoReplyError>()(
  "CliAuthNoReplyError",
  {},
) {
  override get message(): string {
    return "The Ortres server gave no usable reply, so the change may or may not have been made. Check the current state before you retry.";
  }
}

export class CliAuthRefusedError extends Schema.TaggedError<CliAuthRefusedError>()(
  "CliAuthRefusedError",
  { detail: Schema.String },
) {
  override get message(): string {
    return this.detail;
  }
}

const Channel = Schema.fromJsonString(
  Schema.Struct({
    version: Schema.Literal(1),
    pid: Schema.Int,
    port: Schema.Int,
    secret: Schema.String,
  }),
);
type Channel = typeof Channel.Type;

const IssuedPairingLink = Schema.Struct({
  id: Schema.String,
  credential: Schema.String,
  scopes: AuthEnvironmentScopes,
  subject: Schema.String,
  label: Schema.optionalKey(Schema.String),
  createdAt: Schema.DateTimeUtc,
  expiresAt: Schema.DateTimeUtc,
});
const IssuedBearerSession = Schema.Struct({
  sessionId: AuthSessionId,
  token: Schema.String,
  method: Schema.Literal("bearer-access-token"),
  scopes: AuthEnvironmentScopes,
  subject: Schema.String,
  client: AuthClientMetadata,
  expiresAt: Schema.DateTimeUtc,
});
const IssuedMcpClientSession = Schema.Struct({
  sessionId: AuthSessionId,
  token: Schema.String,
});
const encodeCall = Schema.encodeEffect(
  Schema.fromJsonString(
    Schema.Struct({
      call: Schema.String,
      input: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
    }),
  ),
);
const decodeRefusal = Schema.decodeEffect(
  Schema.fromJsonString(Schema.Struct({ error: Schema.String })),
);
const decodeAnswer = <A, I>(value: Schema.Codec<A, I>) =>
  Schema.decodeEffect(Schema.fromJsonString(Schema.Struct({ value: Schema.toCodecJson(value) })));
type Decode<A> = (body: string) => Effect.Effect<{ readonly value: A }, Schema.SchemaError>;
const decodeBoolean = decodeAnswer(Schema.Boolean);
const decodeStrings = decodeAnswer(Schema.Array(Schema.String));
const decodePairingLinks = decodeAnswer(Schema.Array(AuthPairingLink));
const decodeSessions = decodeAnswer(Schema.Array(AuthClientSession));
const decodeConnectDevices = decodeAnswer(Schema.Array(AuthConnectDevice));
const decodeIssuedPairingLink = decodeAnswer(IssuedPairingLink);
const decodeIssuedBearerSession = decodeAnswer(IssuedBearerSession);
const decodeIssuedMcpClientSession = decodeAnswer(IssuedMcpClientSession);
const decodeChannel = Schema.decodeEffect(Channel);

const isSqliteBusy = (cause: unknown) =>
  cause instanceof Error && "errcode" in cause && cause.errcode === 5;

/**
 * The lock ortresd holds while it signs clients in, but shared: commands do not wait for each
 * other, and ortresd cannot take over while one holds it.
 */
const takeSharedLock = (lockPath: string) =>
  Effect.try({
    try: () => {
      const db = new NodeSqlite.DatabaseSync(lockPath, { timeout: 0 });
      try {
        db.exec("BEGIN; SELECT * FROM sqlite_schema;");
        return db;
      } catch (cause) {
        db.close();
        if (isSqliteBusy(cause)) return undefined;
        throw cause;
      }
    },
    catch: (cause) => new CliAuthLockError({ lockPath, cause }),
  });

type Reply = { readonly status: number; readonly body: string };

/** `None` when the request reached nobody. */
const send = (channel: Channel, body: string) =>
  Effect.callback<Option.Option<Reply>, CliAuthNoReplyError>((resume) => {
    const request = NodeHttp.request(
      {
        host: "127.0.0.1",
        port: channel.port,
        path: CHANNEL_PATH,
        method: "POST",
        // The shared agent can follow proxy variables.
        agent: false,
        headers: { "content-type": "application/json", "x-ortres-cli": channel.secret },
      },
      (response) => {
        const chunks: Array<Buffer> = [];
        response.on("data", (chunk: Buffer) => chunks.push(chunk));
        response.on("error", () => resume(Effect.fail(new CliAuthNoReplyError())));
        response.on("end", () =>
          resume(
            Effect.succeedSome({
              status: response.statusCode ?? 0,
              body: Buffer.concat(chunks).toString("utf8"),
            }),
          ),
        );
      },
    );
    request.on("error", (cause: NodeJS.ErrnoException) =>
      resume(
        cause.code === "ECONNREFUSED" ? Effect.succeedNone : Effect.fail(new CliAuthNoReplyError()),
      ),
    );
    request.end(body);
    return Effect.sync(() => request.destroy());
  }).pipe(
    Effect.timeout(REQUEST_TIMEOUT),
    Effect.catchTags({ TimeoutError: () => Effect.fail(new CliAuthNoReplyError()) }),
  );

/** `None` when what listens there is not the ortresd that owns sign-in now, or not yet. */
const ask = Effect.fn("cliAuth.ask")(function* <A>(
  channel: Channel,
  call: string,
  input: Record<string, unknown> | undefined,
  decode: Decode<A>,
) {
  const request = yield* encodeCall({ call, input }).pipe(Effect.orDie);
  const reply = yield* send(channel, request);
  if (Option.isNone(reply)) return Option.none<A>();
  const { status, body } = reply.value;
  if (status === 401 || status === 404 || status === 503) return Option.none<A>();
  if (status === 200) {
    return yield* decode(body).pipe(
      Effect.map(({ value }) => Option.some(value)),
      // The cause would quote the credential.
      Effect.mapError(() => new CliAuthNoReplyError()),
    );
  }
  if (status === 500) {
    const { error } = yield* decodeRefusal(body).pipe(
      Effect.mapError(() => new CliAuthNoReplyError()),
    );
    return yield* new CliAuthRefusedError({ detail: error });
  }
  return yield* new CliAuthRefusedError({
    detail: `The Ortres server refused this command (${status}), so nothing was changed.`,
  });
});

type SignIn = EnvironmentAuth.EnvironmentAuth["Service"];

const make = Effect.fn("cliAuth.make")(function* <E, R, E2, R2>(
  layerSignIn: Layer.Layer<EnvironmentAuth.EnvironmentAuth, E, R>,
  layerDatabase: Layer.Layer<never, E2, R2>,
  attempts = SETTLE_ATTEMPTS,
) {
  const { dbPath, secretsDir } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const context = yield* Effect.context<R | R2 | Layer.Services<typeof ManagedPolicy.layer>>();
  const scope = yield* Effect.scope;
  const memoMap = yield* Layer.makeMemoMap;
  const lockPath = NodePath.join(NodePath.dirname(dbPath), AUTH_LOCK_FILE);

  /** Runs `use` with the lock held throughout, or not at all: `None` when ortresd has it. */
  const whileOrtresdCannotOwn = <A, E3, R3>(use: Effect.Effect<A, E3, R3>) =>
    Effect.acquireUseRelease(
      takeSharedLock(lockPath),
      (lock) => (lock === undefined ? Effect.succeedNone : Effect.asSome(use)),
      (lock) => Effect.sync(() => lock?.close()),
    );

  let isDatabaseOpen = false;
  const openDatabase = Layer.buildWithMemoMap(layerDatabase, memoMap, scope).pipe(
    Effect.andThen(Effect.sync(() => (isDatabaseOpen = true))),
  );
  // Building it can already write: it creates the signing key and drops clients a policy forbids.
  const signIn = Layer.buildWithMemoMap(layerSignIn, memoMap, scope).pipe(
    Effect.map((built): SignIn => Context.get(built, EnvironmentAuth.EnvironmentAuth)),
  );

  const here = Effect.fn("cliAuth.here")(function* <A, E3>(
    use: (auth: SignIn) => Effect.Effect<A, E3>,
  ) {
    if (!isDatabaseOpen) {
      // Migrations wait for every ortresd lock, so for the one held here too if it were held.
      if (Option.isNone(yield* whileOrtresdCannotOwn(Effect.void))) return Option.none<A>();
      yield* openDatabase;
    }
    return yield* whileOrtresdCannotOwn(Effect.flatMap(signIn, use));
  }, Effect.provideContext(context));

  const readChannel = fs.readFileString(NodePath.join(secretsDir, CHANNEL_FILE)).pipe(
    Effect.flatMap(decodeChannel),
    Effect.option,
    // A killed server leaves its file behind.
    Effect.map(Option.filter(({ pid }) => isProcessAlive(pid))),
  );

  /** The lock alone decides who runs it. Each `None` means that nothing was changed. */
  const byOwner = Effect.fn("cliAuth.byOwner")(function* <A, E3, E4>(
    use: (auth: SignIn) => Effect.Effect<A, E3>,
    askOrtresd: (channel: Channel) => Effect.Effect<Option.Option<A>, E4>,
  ) {
    for (let attempt = 0; attempt < attempts; attempt += 1) {
      if (attempt > 0) yield* Effect.sleep(SETTLE_RETRY);
      const done = yield* here(use);
      if (Option.isSome(done)) return done.value;
      const channel = yield* readChannel;
      if (Option.isNone(channel)) continue;
      const answer = yield* askOrtresd(channel.value);
      if (Option.isSome(answer)) return answer.value;
    }
    return yield* new CliAuthUnsettledError({ lockPath });
  });

  const call = <A, E3>(
    name: string,
    input: Record<string, unknown> | undefined,
    decode: Decode<A>,
    use: (auth: SignIn) => Effect.Effect<A, E3>,
  ) => byOwner(use, (channel) => ask(channel, name, input, decode));

  // Now rather than at the first call, which can run while the command owns the state directory;
  // a migration would then wait for the command itself.
  yield* byOwner(
    () => Effect.void,
    () => Effect.succeedSome(undefined),
  );

  return {
    createPairingLink: (input: {
      readonly scopes: ReadonlyArray<AuthEnvironmentScope>;
      readonly label?: string;
      readonly ttl?: Duration.Duration;
    }) =>
      byOwner(
        (auth) => auth.createPairingLink({ ...input, subject: "one-time-token" }),
        Effect.fn("cliAuth.createPairingLink")(function* (channel) {
          // ortresd takes sign-in only without a policy, but one can have been installed since.
          const policy = yield* ManagedPolicy.ManagedPolicy.pipe(
            Effect.provide(ManagedPolicy.layer),
            Effect.provideContext(context),
          );
          if (!ManagedLimits.allowsRemoteClients(policy)) {
            return yield* ManagedLimits.refuseRemoteClients(
              policy,
              "so this server cannot create pairing links",
            );
          }
          return yield* ask(
            channel,
            "createPairingLink",
            { scopes: input.scopes, label: input.label, ttlMs: toMillis(input.ttl) },
            decodeIssuedPairingLink,
          );
        }),
      ),
    listPairingLinks: (input: { readonly excludeSubjects?: ReadonlyArray<string> } = {}) =>
      call("listPairingLinks", input, decodePairingLinks, (auth) => auth.listPairingLinks(input)),
    revokePairingLink: (id: string) =>
      call("revokePairingLink", { id }, decodeBoolean, (auth) => auth.revokePairingLink(id)),
    issueSession: (input: {
      readonly scopes: ReadonlyArray<AuthEnvironmentScope>;
      readonly subject?: string;
      readonly label?: string;
      readonly ttl?: Duration.Duration;
    }) =>
      call(
        "issueSession",
        {
          scopes: input.scopes,
          subject: input.subject,
          label: input.label,
          ttlMs: toMillis(input.ttl),
        },
        decodeIssuedBearerSession,
        (auth) => auth.issueSession(input),
      ),
    /** A command runs as the machine's owner, so its session has full access. */
    issueMcpClientSession: ({ label }: { readonly label: string }) =>
      call("issueMcpClientSession", { label }, decodeIssuedMcpClientSession, (auth) =>
        auth.issueMcpClientSession({
          label,
          access: "full-access",
          peerLink: false,
          client: { deviceType: "bot" },
        }),
      ),
    listSessions: () =>
      call("listSessions", undefined, decodeSessions, (auth) => auth.listSessions()),
    revokeSession: (sessionId: AuthSessionId) =>
      call("revokeSession", { sessionId }, decodeBoolean, (auth) => auth.revokeSession(sessionId)),
    revokeClient: (sessionId: AuthSessionId) =>
      call("revokeClient", { sessionId }, decodeBoolean, (auth) => auth.revokeClient(sessionId)),
    listConnectDevices: () =>
      call("listConnectDevices", undefined, decodeConnectDevices, (auth) =>
        auth.listConnectDevices(),
      ),
    connectRequestsShowingCode: (verificationCode: string) =>
      call("connectRequestsShowingCode", { verificationCode }, decodeStrings, (auth) =>
        auth.connectRequestsShowingCode(verificationCode),
      ),
    connectDevicesShowingCode: (verificationCode: string) =>
      call("connectDevicesShowingCode", { verificationCode }, decodeConnectDevices, (auth) =>
        auth.connectDevicesShowingCode(verificationCode),
      ),
    approveConnectDevice: (pairingLinkId: string) =>
      call("approveConnectDevice", { pairingLinkId }, decodeBoolean, (auth) =>
        auth.approveConnectDevice(pairingLinkId),
      ),
    revokeConnectDevice: (proofKeyThumbprint: string) =>
      call("revokeConnectDevice", { proofKeyThumbprint }, decodeBoolean, (auth) =>
        auth.revokeConnectDevice(proofKeyThumbprint),
      ),
  };
});

const toMillis = (ttl: Duration.Duration | undefined) =>
  ttl === undefined ? undefined : Math.round(Duration.toMillis(ttl));

const makeRuntime = Effect.suspend(() =>
  make(EnvironmentAuth.layerRuntime, SqlitePersistence.layerCliConfig),
);

/**
 * Sign-in for the `t3` commands. Each call is made by the one process that may write it: ortresd
 * while it holds the lock, else this one, which keeps ortresd from taking over until it is done.
 */
export class CliAuth extends Context.Service<CliAuth, Effect.Success<typeof makeRuntime>>()(
  "ortres/cli/cliAuth",
) {}

export const layerRuntime = Layer.effect(CliAuth, makeRuntime);

/** For tests, over another sign-in. */
export const layerOver = <R>(
  layerSignIn: Layer.Layer<EnvironmentAuth.EnvironmentAuth, never, R>,
  attempts?: number,
) => Layer.effect(CliAuth, make(layerSignIn, Layer.empty, attempts));
