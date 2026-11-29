import { useSyncExternalStore } from "react";

export type BackgroundKind = "html" | "image";

export interface HtmlBackgroundSetting {
  /** Older saves are HTML only; an image stores its data URL here. */
  readonly kind?: BackgroundKind;
  readonly html: string;
  readonly name: string;
  readonly enabled: boolean;
  /** 0.1â€“1; the background layer opacity so the UI stays readable over it. */
  readonly opacity: number;
  readonly updatedAt: string;
}

const DB_NAME = "t3-html-background";
const DB_VERSION = 1;
const STORE_NAME = "background";
const RECORD_KEY = "backgrounds";
const LEGACY_RECORD_KEY = "current";
const DEFAULT_SCHEME_KEY = "__default";

type BackgroundMap = Readonly<Record<string, HtmlBackgroundSetting>>;

let backgrounds: BackgroundMap = {};
let hydrated = false;
let hydration: Promise<void> | null = null;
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

function readValue<T>(key: string): Promise<T | null> {
  return openDatabase().then(
    (database) =>
      new Promise<T | null>((resolve) => {
        if (database === null) {
          resolve(null);
          return;
        }
        try {
          const request = database
            .transaction(STORE_NAME, "readonly")
            .objectStore(STORE_NAME)
            .get(key);
          request.onsuccess = () => resolve((request.result as T | undefined) ?? null);
          request.onerror = () => resolve(null);
        } catch {
          resolve(null);
        } finally {
          database.close();
        }
      }),
  );
}

async function readRecord(fallbackSchemeId: string | null): Promise<BackgroundMap> {
  const stored = await readValue<BackgroundMap>(RECORD_KEY);
  if (stored !== null) return stored;
  // A background imported before schemes existed belongs to the scheme that was active.
  const legacy = await readValue<HtmlBackgroundSetting>(LEGACY_RECORD_KEY);
  return legacy === null ? {} : { [keyFor(fallbackSchemeId)]: legacy };
}

async function writeRecord(value: BackgroundMap): Promise<void> {
  const database = await openDatabase();
  if (database === null) return;
  await new Promise<void>((resolve) => {
    try {
      const transaction = database.transaction(STORE_NAME, "readwrite");
      const store = transaction.objectStore(STORE_NAME);
      store.put(value, RECORD_KEY);
      store.delete(LEGACY_RECORD_KEY);
      transaction.oncomplete = () => resolve();
      transaction.onerror = () => resolve();
      transaction.onabort = () => resolve();
    } catch {
      resolve();
    } finally {
      database.close();
    }
  });
}

export function loadHtmlBackgrounds(fallbackSchemeId: string | null = null): Promise<void> {
  if (hydrated) return Promise.resolve();
  if (hydration !== null) return hydration;
  hydration = readRecord(fallbackSchemeId).then((value) => {
    backgrounds = value;
    hydrated = true;
    emit();
  });
  return hydration;
}

function keyFor(themeId: string | null): string {
  return themeId ?? DEFAULT_SCHEME_KEY;
}

function subscribeHtmlBackgrounds(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function commit(next: BackgroundMap) {
  backgrounds = next;
  emit();
  void writeRecord(next);
}

export function useHtmlBackground(themeId: string | null): HtmlBackgroundSetting | null {
  return useSyncExternalStore(
    subscribeHtmlBackgrounds,
    () => backgrounds[keyFor(themeId)] ?? null,
    () => null,
  );
}

export function saveHtmlBackground(
  themeId: string | null,
  input: { html: string; kind?: BackgroundKind; name: string },
): void {
  const key = keyFor(themeId);
  const existing = backgrounds[key];
  commit({
    ...backgrounds,
    [key]: {
      kind: input.kind ?? "html",
      html: input.html,
      name: input.name,
      enabled: true,
      opacity: existing?.opacity ?? 0.6,
      updatedAt: new Date().toISOString(),
    },
  });
}

export function setHtmlBackgroundOpacity(themeId: string | null, opacity: number): void {
  const key = keyFor(themeId);
  const existing = backgrounds[key];
  if (existing === undefined) return;
  commit({
    ...backgrounds,
    [key]: { ...existing, opacity, updatedAt: new Date().toISOString() },
  });
}

export function removeHtmlBackground(themeId: string | null): void {
  const key = keyFor(themeId);
  if (backgrounds[key] === undefined) return;
  const next = { ...backgrounds };
  delete next[key];
  commit(next);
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
  commit(next);
}
