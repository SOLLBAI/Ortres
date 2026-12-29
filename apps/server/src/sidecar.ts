// @effect-diagnostics nodeBuiltinImport:off -- Types of the raw server, before Effect handles requests.
import type * as NodeHttp from "node:http";

import type { ServerSelfUpdateCapability } from "@ortres/contracts";
import * as Config from "effect/Config";
import * as Console from "effect/Console";
import * as Context from "effect/Context";
import type * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";
import * as Socket from "effect/socket/Socket";

/**
 * Set by `ortresd` (rust/crates/ortresd) when it fronts this server: it owns
 * the public port and forwards to this loopback port. The rest of the config
 * (host, port, LAN) still describes the public listener, so printed URLs and
 * the Sharing settings stay right.
 */
export const SidecarConfig = Config.all({
  port: Config.Port("ORTRES_SIDECAR_PORT").pipe(Config.option),
  secret: Config.Redacted("ORTRES_SIDECAR_SECRET").pipe(Config.option),
});

/** Whether ortresd is to sign clients in. Off unless the variable is set; ortresd reads it too. */
export const wantsOrtresdSignIn = Config.Boolean("ORTRES_RUST_AUTH").pipe(
  Config.withDefault(false),
  Effect.orDie,
);

/** Which public listener ortresd opens and what its own methods need to answer like this server. */
export interface SidecarListen {
  readonly host: string | null;
  readonly port: number;
  readonly privateNetworkOnly: boolean;
  readonly mtls: boolean;
  /** The files `mtls` was asked for with; all null for the local PKI. */
  readonly tls: {
    readonly certPath: string | null;
    readonly keyPath: string | null;
    readonly caPath: string | null;
  };
  readonly homeDir: string;
  readonly stateDir: string;
  readonly secretsDir: string;
  readonly mtlsDir: string;
  readonly dbPath: string;
  /** ortresd reads the database once it records this migration (SOLLBAI/Ortres#1021). */
  readonly migrationHead: number;
  /** Null when this server runs git through a shell or finds none. */
  readonly gitCommand: string | null;
  readonly collationLocale: string;
  /** An administrator's policy applies, whose defaults and locks ortresd does not read. */
  readonly managedPolicy: boolean;
  readonly marketplaceLibraryDir: string;
  /** The catalog is code, so ortresd takes it from here rather than keep a copy. */
  readonly marketplaceCatalog: ReadonlyArray<unknown> | null;
  /** Where this server runs its tools. */
  readonly cwd: string;
  /** Null when nothing can update this server, which ortresd then tells a client that asks. */
  readonly serverSelfUpdate: ServerSelfUpdateCapability | null;
  /** What `server.getConfig` says of this process and its options (server_get_config.rs). */
  readonly serverFacts: {
    readonly mode: string;
    readonly development: boolean;
    readonly tailscaleServeEnabled: boolean;
    readonly tailscaleServePort: number;
    readonly desktopAppUpdate: boolean;
    readonly version: string;
    readonly architecture: string;
    readonly process: {
      readonly executablePath: string;
      /** The first two, which name the entry script. */
      readonly arguments: ReadonlyArray<string>;
      readonly isExecutable: boolean;
      readonly invokedAs: string;
      readonly workingDirectory: string;
      readonly homeDirectory: string;
    };
  };
}

export const sidecarListenLine = (listen: SidecarListen): string =>
  `ORTRES_SIDECAR_LISTEN ${JSON.stringify(listen)}`;

/**
 * How this server and the ortresd in front of it meet. By default the parent of both carries the
 * line from stdout and waits for ortresd itself; a server that started ortresd does both here.
 */
export const SidecarHost = Context.Reference<{
  readonly listening: (listen: SidecarListen) => Effect.Effect<void>;
  /** Completes once clients reach this server through ortresd. */
  readonly ready: Effect.Effect<void>;
  /**
   * Where ortresd listens, once `ready`, for the addresses this server hands out. Undefined when
   * this server's own listener is the one to name.
   */
  readonly publicListener: Effect.Effect<
    { readonly host: string | null; readonly port: number } | undefined
  >;
}>("ortres/sidecar/SidecarHost", {
  defaultValue: () => ({
    listening: (listen) => Console.log(sidecarListenLine(listen)),
    ready: Effect.void,
    publicListener: Effect.undefined,
  }),
});

/** Marks a request forwarded by ortresd; clients cannot know its value. */
const SIDECAR_HEADER = "x-ortres-sidecar";

export const isSidecarRequest = (
  headers: Readonly<Record<string, string | undefined>>,
  secret: Option.Option<Redacted.Redacted<string>>,
): boolean => {
  const presented = headers[SIDECAR_HEADER];
  if (Option.isNone(secret) || presented === undefined) return false;
  const expected = Redacted.value(secret.value);
  if (presented.length !== expected.length) return false;
  // Constant time, so the header cannot be guessed one character at a time.
  let difference = 0;
  for (let index = 0; index < expected.length; index += 1) {
    difference |= presented.charCodeAt(index) ^ expected.charCodeAt(index);
  }
  return difference === 0;
};

/** Marks an upgrade whose end-to-end encryption ortresd ends itself, so this server must not. */
const SIDECAR_E2EE_HEADER = "x-ortres-sidecar-e2ee";

export const isE2eeEndedBySidecar = (
  headers: Readonly<Record<string, string | undefined>>,
  secret: Option.Option<Redacted.Redacted<string>>,
): boolean => headers[SIDECAR_E2EE_HEADER] === "1" && isSidecarRequest(headers, secret);

/**
 * For a server whose clients need a certificate. ortresd asks them for it and this server listens
 * without TLS on loopback, so whoever connects there directly is cut off, as in the handshake.
 */
export const requireSidecar = <T extends NodeHttp.Server>(
  server: T,
  secret: Option.Option<Redacted.Redacted<string>>,
): T => {
  const emit = server.emit.bind(server);
  server.emit = ((event: string, ...args: Array<unknown>) => {
    if (event === "request" || event === "upgrade") {
      const request = args[0] as NodeHttp.IncomingMessage;
      // Node joins a repeated header of this name, so it is never a list.
      const headers = request.headers as Record<string, string | undefined>;
      if (!isSidecarRequest(headers, secret)) {
        request.socket.destroy();
        return true;
      }
    }
    return emit(event, ...args);
  }) as T["emit"];
  return server;
};

interface SidecarSession {
  readonly scopes: ReadonlyArray<string>;
  readonly sessionId: string;
  readonly subject: string;
  readonly expiresAt?: DateTime.DateTime;
}

/**
 * First frame on an ortresd-forwarded `/ws` socket, before any encryption.
 * ortresd reads it to authorize the methods it answers itself and never
 * passes it to the client.
 */
const sidecarSessionFrame = ({ scopes, sessionId, subject, expiresAt }: SidecarSession): string =>
  JSON.stringify({ _tag: "OrtresdSession", scopes, sessionId, subject, expiresAt });

/**
 * Writes the session frame once the socket opens. A write waits for the open,
 * and the upgrade only completes when the RPC server takes the reader, so the
 * write runs beside it. Nothing else is written before requests are read.
 */
export const withSidecarSessionFrame = (
  socket: Socket.Socket,
  session: SidecarSession,
): Socket.Socket =>
  Socket.make({
    reader: Effect.tap(socket.reader, () =>
      socket.writer.pipe(
        Effect.flatMap((writer) => writer.write(sidecarSessionFrame(session))),
        // A failed write means a dead socket; ortresd closes one with no session frame.
        Effect.ignore,
        Effect.forkScoped,
      ),
    ),
    writer: socket.writer,
  });
