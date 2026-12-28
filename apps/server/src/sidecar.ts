import type { ServerSelfUpdateCapability } from "@ortres/contracts";
import * as Config from "effect/Config";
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

/**
 * The stdout line that tells ortresd which public listener to open and what its own methods need
 * to answer like this server.
 */
export const sidecarListenLine = (listen: {
  readonly host: string | null;
  readonly port: number;
  readonly privateNetworkOnly: boolean;
  readonly mtls: boolean;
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
}): string => `ORTRES_SIDECAR_LISTEN ${JSON.stringify(listen)}`;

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

interface SidecarSession {
  readonly scopes: ReadonlyArray<string>;
  readonly sessionId: string;
}

/**
 * First frame on an ortresd-forwarded `/ws` socket, before any encryption.
 * ortresd reads it to authorize the methods it answers itself and never
 * passes it to the client.
 */
const sidecarSessionFrame = ({ scopes, sessionId }: SidecarSession): string =>
  JSON.stringify({ _tag: "OrtresdSession", scopes, sessionId });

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
