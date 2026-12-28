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
 * The stdout line that tells ortresd which public listener to open, the
 * paths its file methods need to answer like this server (home for `~`, and
 * the state folders whose files reads refuse), the database it may read
 * once it records this build's migrations (SOLLBAI/Ortres#1021), and the git
 * this server runs, or null when it runs git through a shell or finds none.
 * `managedPolicy` says an administrator's policy applies, whose settings
 * defaults and locks ortresd does not read.
 * The marketplace catalog is code, so ortresd takes it from here rather than keep a copy.
 * `cwd` is where this server runs its tools. Without a `serverSelfUpdate` nothing can update this
 * server, which ortresd then tells a client that asks.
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
  readonly migrationHead: number;
  readonly gitCommand: string | null;
  readonly collationLocale: string;
  readonly managedPolicy: boolean;
  readonly marketplaceLibraryDir: string;
  readonly marketplaceCatalog: ReadonlyArray<unknown> | null;
  readonly cwd: string;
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

/**
 * First frame on an ortresd-forwarded `/ws` socket, before any encryption.
 * ortresd reads it to authorize the methods it answers itself and never
 * passes it to the client.
 */
const sidecarSessionFrame = (scopes: ReadonlyArray<string>): string =>
  JSON.stringify({ _tag: "OrtresdSession", scopes });

/**
 * Writes the session frame once the socket opens. A write waits for the open,
 * and the upgrade only completes when the RPC server takes the reader, so the
 * write runs beside it. Nothing else is written before requests are read.
 */
export const withSidecarSessionFrame = (
  socket: Socket.Socket,
  scopes: ReadonlyArray<string>,
): Socket.Socket =>
  Socket.make({
    reader: Effect.tap(socket.reader, () =>
      socket.writer.pipe(
        Effect.flatMap((writer) => writer.write(sidecarSessionFrame(scopes))),
        // A failed write means a dead socket; ortresd closes one with no session frame.
        Effect.ignore,
        Effect.forkScoped,
      ),
    ),
    writer: socket.writer,
  });
