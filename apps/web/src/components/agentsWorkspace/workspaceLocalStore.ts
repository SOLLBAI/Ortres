import { purgeDeletedGroups } from "./teamDeletion";
import type { AgentsWorkspaceState } from "./types";
import { normalizeWorkspaceState, parseWorkspaceState } from "./workspaceData";

const STORAGE_PREFIX = "ortres.agents-workspace.v1";
const LEGACY_STORAGE_PREFIX = "nexus.agents-workspace.v1";
const DB_NAME = "ortres-agents-workspace";
const DB_VERSION = 1;
const STORE_NAME = "slices";
const HEAD = "head";
const META = "meta";
const TASKS = "tasks";
const REQUESTS = "requests";
const EVENTS = "events";
const MESSAGES = "messages/";
const NO_REQUESTS: ReadonlyArray<never> = [];

export function legacyStorageKey(projectId: string): string {
  return `${LEGACY_STORAGE_PREFIX}:${projectId}`;
}

function pendingKey(projectId: string): string {
  return `${STORAGE_PREFIX}:${projectId}:pending`;
}

/** The pending flag as builds before the Ortres rename named it; read as a fallback, then dropped. */
function legacyPendingKey(projectId: string): string {
  return `${legacyStorageKey(projectId)}:pending`;
}

/** Where slices live. IndexedDB in the app; tests pass an in-memory one. */
export interface WorkspaceSliceBackend {
  /** Null when the backend cannot be read; an empty map when it holds nothing for the project. */
  readAll(projectId: string): Promise<ReadonlyMap<string, unknown> | null>;
  /** Writes every put and delete in one transaction; resolves false when it did not commit. */
  write(
    projectId: string,
    puts: ReadonlyMap<string, unknown>,
    deletes: ReadonlyArray<string>,
  ): Promise<boolean>;
  clear(projectId: string): Promise<void>;
}

/** The small flags that stay in localStorage, and the legacy whole-document copy. */
export interface WorkspaceFlagStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

type Slices = Map<string, unknown>;

interface Head {
  readonly version: 1;
  readonly projectId: string;
  readonly updatedAt: string;
}

/** What the workspace shows until its browser copy has loaded. */
export function emptyWorkspace(projectId: string): AgentsWorkspaceState {
  return {
    version: 1,
    projectId,
    // A new workspace never had the old Stop all pauses (see clearStopAllPauses).
    stopAllPausesCleared: true,
    agents: [],
    edges: [],
    groups: [],
    tasks: [],
    messages: {},
    events: [],
    viewport: { x: 0, y: 0, zoom: 1 },
    updatedAt: new Date(0).toISOString(),
  };
}

/** Splits the workspace into the slices it is stored as; each value keeps the state's own refs. */
export function workspaceSlices(state: AgentsWorkspaceState): Slices {
  const {
    messages,
    tasks,
    groupRequests,
    events,
    updatedAt,
    version: _version,
    projectId: _projectId,
    ...meta
  } = state;
  const slices: Slices = new Map();
  const head: Head = { version: 1, projectId: state.projectId, updatedAt };
  slices.set(HEAD, head);
  slices.set(META, meta);
  slices.set(TASKS, tasks);
  slices.set(REQUESTS, groupRequests ?? NO_REQUESTS);
  slices.set(EVENTS, events);
  for (const [conversationId, list] of Object.entries(messages)) {
    slices.set(`${MESSAGES}${conversationId}`, list);
  }
  return slices;
}

/** Meta is a fresh object per split, so it is compared by the refs it holds. */
function sameSlice(previous: unknown, next: unknown): boolean {
  if (previous === next) return true;
  if (
    typeof previous !== "object" ||
    typeof next !== "object" ||
    previous === null ||
    next === null ||
    Array.isArray(previous) ||
    Array.isArray(next)
  ) {
    return false;
  }
  const a = previous as Record<string, unknown>;
  const b = next as Record<string, unknown>;
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((key) => Object.hasOwn(b, key) && a[key] === b[key]);
}

/** The slices that changed since `previous` was stored, and the ones that no longer exist. */
export function diffWorkspaceSlices(
  previous: ReadonlyMap<string, unknown> | null,
  next: ReadonlyMap<string, unknown>,
): { readonly puts: Slices; readonly deletes: ReadonlyArray<string> } {
  const puts: Slices = new Map();
  for (const [key, value] of next) {
    if (previous === null || !previous.has(key) || !sameSlice(previous.get(key), value)) {
      puts.set(key, value);
    }
  }
  const deletes = previous === null ? [] : [...previous.keys()].filter((key) => !next.has(key));
  return { puts, deletes };
}

/** Rebuilds a workspace from its stored slices; null when no complete copy is stored. */
export function workspaceFromSlices(
  slices: ReadonlyMap<string, unknown>,
  projectId: string,
): AgentsWorkspaceState | null {
  const head = slices.get(HEAD) as Head | undefined;
  const meta = slices.get(META);
  if (head === undefined || typeof meta !== "object" || meta === null) return null;
  const messages: Record<string, unknown> = {};
  for (const [key, value] of slices) {
    if (key.startsWith(MESSAGES)) messages[key.slice(MESSAGES.length)] = value;
  }
  return normalizeWorkspaceState(
    {
      ...meta,
      tasks: slices.get(TASKS),
      groupRequests: slices.get(REQUESTS),
      events: slices.get(EVENTS),
      messages,
      updatedAt: head.updatedAt,
    },
    projectId,
  );
}

export type LocalWorkspaceLoad = {
  readonly state: AgentsWorkspaceState;
  /** This browser held a parseable workspace before the first server read. */
  readonly localCopy: boolean;
  /** The local copy holds edits that a server save has not confirmed. */
  readonly pendingLocalEdits: boolean;
};

export interface WorkspaceLocalStore {
  load(projectId: string, workspaceRoot: string): Promise<LocalWorkspaceLoad>;
  /** Queues an async write of the slices that changed since the last write. */
  save(state: AgentsWorkspaceState): Promise<void>;
  /** Marks whether the browser copy may hold edits the server has not confirmed. */
  markPending(projectId: string, pending: boolean): void;
}

export function createWorkspaceLocalStore(options: {
  readonly backend: WorkspaceSliceBackend | null;
  readonly storage: () => WorkspaceFlagStorage | null;
}): WorkspaceLocalStore {
  const { backend } = options;
  const storage = () => {
    try {
      return options.storage();
    } catch {
      return null;
    }
  };
  // The slices each project last handed to the backend, so a save writes only what changed.
  const written = new Map<string, ReadonlyMap<string, unknown>>();
  const queues = new Map<string, Promise<void>>();

  const enqueue = (projectId: string, task: () => Promise<void>): Promise<void> => {
    const next = (queues.get(projectId) ?? Promise.resolve()).then(task, task);
    queues.set(projectId, next);
    return next;
  };

  const dropCopy = async (projectId: string) => {
    written.delete(projectId);
    try {
      storage()?.removeItem(pendingKey(projectId));
      storage()?.removeItem(legacyPendingKey(projectId));
    } catch {
      // In-memory state stays usable.
    }
    await backend?.clear(projectId);
  };

  const readLegacy = (projectId: string): AgentsWorkspaceState | null => {
    try {
      const raw = storage()?.getItem(legacyStorageKey(projectId)) ?? null;
      return raw === null ? null : parseWorkspaceState(raw, projectId);
    } catch {
      return null;
    }
  };

  const readPending = (projectId: string): boolean => {
    try {
      const flags = storage();
      return (
        flags?.getItem(pendingKey(projectId)) === "1" ||
        flags?.getItem(legacyPendingKey(projectId)) === "1"
      );
    } catch {
      return false;
    }
  };

  const load = async (projectId: string, _workspaceRoot: string): Promise<LocalWorkspaceLoad> => {
    await queues.get(projectId);
    const stored = backend === null ? null : await backend.readAll(projectId);
    let state = stored === null ? null : workspaceFromSlices(stored, projectId);
    if (state !== null) written.set(projectId, workspaceSlices(state));
    if (state === null && stored !== null && backend !== null) {
      // The copy older builds kept in localStorage moves over once, then leaves localStorage.
      const legacy = readLegacy(projectId);
      if (legacy !== null) {
        state = legacy;
        const slices = workspaceSlices(legacy);
        const { deletes } = diffWorkspaceSlices(stored, slices);
        if (await backend.write(projectId, slices, deletes)) {
          written.set(projectId, slices);
          try {
            storage()?.removeItem(legacyStorageKey(projectId));
          } catch {
            // The legacy copy is read again next time; the write is idempotent.
          }
        }
      }
    }
    if (state === null) {
      return {
        // A new project starts empty: the user creates their own agents and teams.
        state: { ...emptyWorkspace(projectId), updatedAt: new Date().toISOString() },
        localCopy: false,
        pendingLocalEdits: false,
      };
    }
    // Closing the app past a deleted team's undo window must not resurrect it on next open.
    return {
      state: purgeDeletedGroups(state, Date.now()),
      localCopy: true,
      pendingLocalEdits: readPending(projectId),
    };
  };

  const save = (state: AgentsWorkspaceState): Promise<void> => {
    if (backend === null) return Promise.resolve();
    const projectId = state.projectId;
    const slices = workspaceSlices(state);
    return enqueue(projectId, async () => {
      const { puts, deletes } = diffWorkspaceSlices(written.get(projectId) ?? null, slices);
      if (puts.size === 0 && deletes.length === 0) return;
      const committed = await backend.write(projectId, puts, deletes);
      if (committed) {
        written.set(projectId, slices);
        return;
      }
      // A partial or stale copy marked pending would replace the server's newer one on the next
      // open, so drop it and let the server win.
      await dropCopy(projectId);
    });
  };

  const markPending = (projectId: string, pending: boolean) => {
    try {
      const flags = storage();
      if (flags === null) return;
      if (pending) flags.setItem(pendingKey(projectId), "1");
      else flags.removeItem(pendingKey(projectId));
      // The old name is only read as a fallback; once this build has written, it goes.
      flags.removeItem(legacyPendingKey(projectId));
    } catch {
      // A full quota must not take the workspace down; in-memory state stays usable.
    }
  };

  return { load, save, markPending };
}

function sliceKey(projectId: string, slice: string): string {
  return `${projectId}\u0000${slice}`;
}

function projectRange(projectId: string): IDBKeyRange {
  return IDBKeyRange.bound(`${projectId}\u0000`, `${projectId}\u0001`, false, true);
}

let database: Promise<IDBDatabase | null> | null = null;

function openDatabase(): Promise<IDBDatabase | null> {
  if (database !== null) return database;
  database = new Promise((resolve) => {
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(DB_NAME, DB_VERSION);
    } catch {
      resolve(null);
      return;
    }
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(STORE_NAME)) {
        request.result.createObjectStore(STORE_NAME);
      }
    };
    request.onsuccess = () => {
      const opened = request.result;
      opened.onversionchange = () => {
        opened.close();
        database = null;
      };
      resolve(opened);
    };
    request.onerror = () => resolve(null);
    request.onblocked = () => resolve(null);
  });
  void database.then((opened) => {
    if (opened === null) database = null;
  });
  return database;
}

function transactionDone(transaction: IDBTransaction): Promise<boolean> {
  return new Promise((resolve) => {
    transaction.oncomplete = () => resolve(true);
    transaction.onerror = () => resolve(false);
    transaction.onabort = () => resolve(false);
  });
}

export function createIndexedDbSliceBackend(): WorkspaceSliceBackend | null {
  if (typeof indexedDB === "undefined") return null;
  return {
    async readAll(projectId) {
      const db = await openDatabase();
      if (db === null) return null;
      try {
        const transaction = db.transaction(STORE_NAME, "readonly");
        const store = transaction.objectStore(STORE_NAME);
        const range = projectRange(projectId);
        const keysRequest = store.getAllKeys(range);
        const valuesRequest = store.getAll(range);
        if (!(await transactionDone(transaction))) return null;
        const prefix = sliceKey(projectId, "");
        const slices = new Map<string, unknown>();
        const keys = keysRequest.result as ReadonlyArray<string>;
        const values = valuesRequest.result as ReadonlyArray<unknown>;
        keys.forEach((key, index) => slices.set(key.slice(prefix.length), values[index]));
        return slices;
      } catch {
        return null;
      }
    },
    async write(projectId, puts, deletes) {
      const db = await openDatabase();
      if (db === null) return false;
      try {
        const transaction = db.transaction(STORE_NAME, "readwrite");
        const store = transaction.objectStore(STORE_NAME);
        for (const key of deletes) store.delete(sliceKey(projectId, key));
        for (const [key, value] of puts) store.put(value, sliceKey(projectId, key));
        return await transactionDone(transaction);
      } catch {
        return false;
      }
    },
    async clear(projectId) {
      const db = await openDatabase();
      if (db === null) return;
      try {
        const transaction = db.transaction(STORE_NAME, "readwrite");
        transaction.objectStore(STORE_NAME).delete(projectRange(projectId));
        await transactionDone(transaction);
      } catch {
        // Nothing more to do; the pending flag is already cleared.
      }
    },
  };
}

/** The app's store: IndexedDB slices, with the pending flag in localStorage. */
export const workspaceLocalStore = createWorkspaceLocalStore({
  backend: createIndexedDbSliceBackend(),
  storage: () => (typeof window === "undefined" ? null : window.localStorage),
});
