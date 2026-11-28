import { useSyncExternalStore } from "react";

export interface HtmlBackgroundSetting {
  readonly html: string;
  readonly name: string;
  readonly enabled: boolean;
  /** 0.1Ã¢â‚¬â€œ1; the iframe opacity so the UI stays readable over it. */
  readonly opacity: number;
  readonly updatedAt: string;
}

const DB_NAME = "t3-html-background";
const DB_VERSION = 1;
const STORE_NAME = "background";
const RECORD_KEY = "current";

let current: HtmlBackgroundSetting | null = null;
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

async function readRecord(): Promise<HtmlBackgroundSetting | null> {
  const database = await openDatabase();
  if (database === null) return null;
  return new Promise((resolve) => {
    try {
      const request = database
        .transaction(STORE_NAME, "readonly")
        .objectStore(STORE_NAME)
        .get(RECORD_KEY);
      request.onsuccess = () => {
        const value = request.result as HtmlBackgroundSetting | undefined;
        resolve(value ?? null);
      };
      request.onerror = () => resolve(null);
    } catch {
      resolve(null);
    } finally {
      database.close();
    }
  });
}

async function writeRecord(value: HtmlBackgroundSetting | null): Promise<void> {
  const database = await openDatabase();
  if (database === null) return;
  await new Promise<void>((resolve) => {
    try {
      const transaction = database.transaction(STORE_NAME, "readwrite");
      const store = transaction.objectStore(STORE_NAME);
      if (value === null) store.delete(RECORD_KEY);
      else store.put(value, RECORD_KEY);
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

export function loadHtmlBackground(): Promise<void> {
  if (hydrated) return Promise.resolve();
  if (hydration !== null) return hydration;
  hydration = readRecord().then((value) => {
    current = value;
    hydrated = true;
    emit();
  });
  return hydration;
}

function getHtmlBackground(): HtmlBackgroundSetting | null {
  return current;
}

function subscribeHtmlBackground(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function commit(next: HtmlBackgroundSetting | null) {
  current = next;
  emit();
  void writeRecord(next);
}

export function useHtmlBackground(): HtmlBackgroundSetting | null {
  return useSyncExternalStore(subscribeHtmlBackground, getHtmlBackground, () => null);
}

export function saveHtmlBackground(input: { html: string; name: string }): void {
  commit({
    html: input.html,
    name: input.name,
    enabled: true,
    opacity: 0.6,
    updatedAt: new Date().toISOString(),
  });
}

export function setHtmlBackgroundEnabled(enabled: boolean): void {
  if (current === null) return;
  commit({ ...current, enabled, updatedAt: new Date().toISOString() });
}

export function setHtmlBackgroundOpacity(opacity: number): void {
  if (current === null) return;
  commit({ ...current, opacity, updatedAt: new Date().toISOString() });
}

export function removeHtmlBackground(): void {
  commit(null);
}
