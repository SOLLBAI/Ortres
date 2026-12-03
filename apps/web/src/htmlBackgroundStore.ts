import { useSyncExternalStore } from "react";

export type BackgroundKind = "html" | "image";

export interface HtmlBackgroundSetting {
  /** Older saves are HTML only; an image stores its data URL here. */
  readonly kind?: BackgroundKind;
  readonly html: string;
  readonly name: string;
  readonly enabled: boolean;
  /** 0.1–1; the background layer opacity so the UI stays readable over it. */
  readonly opacity: number;
  readonly updatedAt: string;
  /** New only when the content changes, so an opacity edit does not reload the layer. */
  readonly revision?: string;
}

const DB_NAME = "t3-html-background";
const DB_VERSION = 1;
const STORE_NAME = "background";
const RECORD_KEY = "backgrounds";
const LEGACY_RECORD_KEY = "current";
const DEFAULT_SCHEME_KEY = "__default";

export type HtmlBackgroundLoadState =
  | { readonly status: "idle" }
  | { readonly status: "loading" }
  | { readonly status: "ready" }
  | { readonly status: "error" };

type BackgroundMap = Readonly<Record<string, HtmlBackgroundSetting>>;

let backgrounds: BackgroundMap = {};
let hydrated = false;
let hydration: Promise<HtmlBackgroundLoadState> | null = null;
let loadState: HtmlBackgroundLoadState = { status: "idle" };
const READY_LOAD_STATE: HtmlBackgroundLoadState = { status: "ready" };
// Changes made before hydration must win over the stored copy, and the merged map is what
// gets written back, so a slow read cannot erase a background the user just imported.
const pendingEdits = new Map<string, HtmlBackgroundSetting | null>();
let writeQueue: Promise<void> = Promise.resolve();
const listeners = new Set<() => void>();

function emit() {
  for (const listener of listeners) listener();
}

function openDatabase(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") return Promise.resolve(null);
  return new Promise((resolve) => {
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(DB_NAME, DB_VERSION);
    } catch {
      resolve(null);
      return;
    }
    request.onupgradeneeded = () => {
      const database = request.result;
      if (!database.objectStoreNames.contains(STORE_NAME)) {
        database.createObjectStore(STORE_NAME);
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => resolve(null);
    request.onblocked = () => resolve(null);
  });
}

type ReadOutcome<T> = { readonly ok: true; readonly value: T | null } | { readonly ok: false };

function readValue<T>(key: string): Promise<ReadOutcome<T>> {
  return openDatabase().then(
    (database) =>
      new Promise<ReadOutcome<T>>((resolve) => {
        if (database === null) {
          resolve({ ok: false });
          return;
        }
        try {
          const request = database
            .transaction(STORE_NAME, "readonly")
            .objectStore(STORE_NAME)
            .get(key);
          request.onsuccess = () =>
            resolve({ ok: true, value: (request.result as T | undefined) ?? null });
          request.onerror = () => resolve({ ok: false });
        } catch {
          resolve({ ok: false });
        } finally {
          database.close();
        }
      }),
  );
}

async function readRecord(fallbackSchemeId: string | null): Promise<BackgroundMap> {
  const stored = await readValue<BackgroundMap>(RECORD_KEY);
  // A failed read is not an empty store: hydrating as empty would hide a saved background
  // until the next launch and make the failure look intermittent.
  if (!stored.ok) throw new Error("background-store-read-failed");
  if (stored.value !== null) return stored.value;
  // A background imported before schemes existed belongs to the scheme that was active.
  const legacy = await readValue<HtmlBackgroundSetting>(LEGACY_RECORD_KEY);
  if (!legacy.ok) throw new Error("background-store-read-failed");
  return legacy.value === null ? {} : { [keyFor(fallbackSchemeId)]: legacy.value };
}

function writeRecord(value: BackgroundMap): Promise<boolean> {
  return openDatabase().then(
    (database) =>
      new Promise<boolean>((resolve) => {
        if (database === null) {
          resolve(false);
          return;
        }
        try {
          const transaction = database.transaction(STORE_NAME, "readwrite");
          const store = transaction.objectStore(STORE_NAME);
          store.put(value, RECORD_KEY);
          store.delete(LEGACY_RECORD_KEY);
          transaction.oncomplete = () => resolve(true);
          transaction.onerror = () => resolve(false);
          transaction.onabort = () => resolve(false);
        } catch {
          resolve(false);
        } finally {
          database.close();
        }
      }),
  );
}

function queueWrite(): void {
  writeQueue = writeQueue.then(async () => {
    const value = backgrounds;
    if (await writeRecord(value)) return;
    // One retry covers a transient open/transaction failure; the next edit tries again.
    await writeRecord(value);
  });
}

function applyPendingEdits(stored: BackgroundMap): BackgroundMap {
  if (pendingEdits.size === 0) return stored;
  const next: Record<string, HtmlBackgroundSetting> = { ...stored };
  for (const [key, setting] of pendingEdits) {
    if (setting === null) delete next[key];
    else next[key] = setting;
  }
  return next;
}

export function loadHtmlBackgrounds(
  fallbackSchemeId: string | null = null,
): Promise<HtmlBackgroundLoadState> {
  if (hydrated) return Promise.resolve({ status: "ready" });
  if (hydration !== null) return hydration;
  loadState = { status: "loading" };
  emit();
  hydration = readRecord(fallbackSchemeId).then(
    (stored) => {
      const editedBeforeHydration = pendingEdits.size > 0;
      backgrounds = applyPendingEdits(stored);
      pendingEdits.clear();
      hydrated = true;
      loadState = { status: "ready" };
      emit();
      if (editedBeforeHydration) queueWrite();
      return loadState;
    },
    () => {
      // Leave hydration unset so the next mount can retry; a transient IndexedDB failure
      // should not turn into a permanently blank background for this launch.
      hydration = null;
      loadState = { status: "error" };
      emit();
      return loadState;
    },
  );
  return hydration;
}

function keyFor(themeId: string | null): string {
  return themeId ?? DEFAULT_SCHEME_KEY;
}

function subscribeHtmlBackgrounds(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function commit(next: BackgroundMap, changedKey: string) {
  backgrounds = next;
  if (!hydrated) pendingEdits.set(changedKey, next[changedKey] ?? null);
  emit();
  if (hydrated) queueWrite();
}

export function useHtmlBackground(themeId: string | null): HtmlBackgroundSetting | null {
  return useSyncExternalStore(
    subscribeHtmlBackgrounds,
    () => backgrounds[keyFor(themeId)] ?? null,
    () => null,
  );
}

export function useHtmlBackgroundLoadState(): HtmlBackgroundLoadState {
  return useSyncExternalStore(
    subscribeHtmlBackgrounds,
    () => loadState,
    () => READY_LOAD_STATE,
  );
}

export function saveHtmlBackground(
  themeId: string | null,
  input: { html: string; kind?: BackgroundKind; name: string },
): void {
  const key = keyFor(themeId);
  const existing = backgrounds[key];
  commit(
    {
      ...backgrounds,
      [key]: {
        kind: input.kind ?? "html",
        html: input.html,
        name: input.name,
        enabled: true,
        opacity: existing?.opacity ?? 0.6,
        updatedAt: new Date().toISOString(),
        revision: `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`,
      },
    },
    key,
  );
}

export function setHtmlBackgroundOpacity(themeId: string | null, opacity: number): void {
  const key = keyFor(themeId);
  const existing = backgrounds[key];
  if (existing === undefined) return;
  commit(
    {
      ...backgrounds,
      [key]: {
        ...existing,
        opacity,
        updatedAt: new Date().toISOString(),
        revision: existing.revision ?? existing.updatedAt,
      },
    },
    key,
  );
}

export function removeHtmlBackground(themeId: string | null): void {
  const key = keyFor(themeId);
  if (backgrounds[key] === undefined) return;
  const next = { ...backgrounds };
  delete next[key];
  commit(next, key);
}

export function getHtmlBackground(themeId: string | null): HtmlBackgroundSetting | null {
  return backgrounds[keyFor(themeId)] ?? null;
}

/** Puts back exactly what a scheme had (or nothing), e.g. when an edit session is cancelled. */
export function restoreHtmlBackground(
  themeId: string | null,
  setting: HtmlBackgroundSetting | null,
): void {
  const key = keyFor(themeId);
  if ((backgrounds[key] ?? null) === setting) return;
  const next = { ...backgrounds };
  if (setting === null) delete next[key];
  else next[key] = setting;
  commit(next, key);
}
