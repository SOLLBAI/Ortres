// @effect-diagnostics nodeBuiltinImport:off - Loads a native library synchronously while the SQLite client starts a connection.
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

// The native library from native/sqlite-worker: one SQLite connection per OS thread instead of
// one V8 isolate (~14 MB) per worker. It answers the same messages as the inline worker script.
interface NativeHandle {
  postMessage(message: unknown): void;
  ref(): void;
  unref(): void;
  terminate(): void;
}

type OnReply = (reply: { readonly type?: string; readonly code?: number }) => void;

interface NativeModule {
  readonly SqliteWorker: new (options: SqliteThreadOptions, onMessage: OnReply) => NativeHandle;
  readonly CheckpointWorker: new (
    options: { readonly filename: string; readonly frames: number; readonly idleMs: number },
    onMessage: OnReply,
  ) => NativeHandle;
}

export interface SqliteThreadOptions {
  readonly filename: string;
  readonly readOnly: boolean;
  readonly requireWal: boolean;
  readonly prepareCacheSize: number;
}

/** The part of `Worker` the SQLite client uses, so either kind of thread can serve it. */
export interface SqliteThread {
  postMessage(message: unknown): void;
  ref(): void;
  unref(): void;
  terminate(): Promise<number>;
  on(event: "message", listener: (message: any) => void): unknown;
  on(event: "error", listener: (error: Error) => void): unknown;
  on(event: "exit", listener: (code: number) => void): unknown;
  once(event: "exit", listener: (code: number) => void): unknown;
}

const LIBRARY = "ortres_sqlite_worker.node";

// What cargo names the library in native/sqlite-worker/target/release.
const cargoOutput = (platform: NodeJS.Platform) =>
  platform === "win32"
    ? "ortres_sqlite_worker.dll"
    : platform === "darwin"
      ? "libortres_sqlite_worker.dylib"
      : "libortres_sqlite_worker.so";

const candidates = (): ReadonlyArray<string> => {
  const override = process.env.ORTRES_SQLITE_WORKER;
  if (override !== undefined && override !== "" && override !== "1") return [override];
  const here = NodePath.dirname(NodeURL.fileURLToPath(import.meta.url));
  const { platform, arch, execPath } = process;
  const staged = NodePath.join("sqlite-worker", `${platform}-${arch}`, LIBRARY);
  return [
    // Beside the bundled server, and beside the single-executable CLI.
    NodePath.join(here, staged),
    NodePath.join(NodePath.dirname(execPath), staged),
    // A `vp run build:sqlite-worker` in a checkout, for development.
    NodePath.join(here, "../../../native/sqlite-worker/target/release", cargoOutput(platform)),
  ];
};

let loaded: NativeModule | null | undefined;

/** Loads the native SQLite worker once, or returns undefined so callers keep the JS worker. */
export const loadNativeSqliteWorker = (): NativeModule | undefined => {
  if (loaded !== undefined) return loaded ?? undefined;
  loaded = null;
  // The kill switch: ORTRES_SQLITE_WORKER=0 keeps every connection on node:sqlite workers.
  if (process.env.ORTRES_SQLITE_WORKER === "0") return undefined;
  for (const file of candidates()) {
    if (!NodeFS.existsSync(file)) continue;
    try {
      const module = { exports: {} as NativeModule };
      process.dlopen(module, file);
      loaded = module.exports;
      break;
    } catch {
      // A library built for another Node ABI or platform: try the next one, then fall back.
    }
  }
  return loaded ?? undefined;
};

class NativeThread extends NodeEvents.EventEmitter implements SqliteThread {
  readonly #handle: NativeHandle;
  readonly #exited: Promise<number>;
  #terminated = false;

  // A thread without an exit reply (the checkpointer) is done once terminated.
  constructor(make: (onMessage: OnReply) => NativeHandle, repliesOnExit: boolean) {
    super();
    let exit: (code: number) => void = () => {};
    this.#exited = new Promise((resolve) => {
      exit = resolve;
    });
    if (!repliesOnExit) {
      this.once("terminated", () => {
        this.#handle.unref();
        exit(1);
      });
    }
    this.#handle = make((reply) => {
      if (reply.type === "exit") {
        this.#handle.unref();
        // A terminated Worker exits with 1 whatever it was doing.
        const code = this.#terminated ? 1 : (reply.code ?? 1);
        exit(code);
        this.emit("exit", code);
        return;
      }
      // A terminated Worker delivers nothing more; its callers already failed their requests.
      if (!this.#terminated) this.emit("message", reply);
    });
  }

  postMessage(message: unknown) {
    // oxlint-disable-next-line unicorn/require-post-message-target-origin -- a native thread, not a window.
    if (!this.#terminated) this.#handle.postMessage(message);
  }

  ref() {
    this.#handle.ref();
  }

  unref() {
    this.#handle.unref();
  }

  terminate() {
    if (!this.#terminated) {
      this.#terminated = true;
      this.#handle.terminate();
      this.emit("terminated");
    }
    return this.#exited;
  }
}

export const startNativeSqliteThread = (
  native: NativeModule,
  options: SqliteThreadOptions,
): SqliteThread =>
  new NativeThread((onMessage) => new native.SqliteWorker(options, onMessage), true);

export const startNativeCheckpointThread = (
  native: NativeModule,
  options: { readonly filename: string; readonly frames: number; readonly idleMs: number },
): SqliteThread =>
  new NativeThread((onMessage) => new native.CheckpointWorker(options, onMessage), false);
