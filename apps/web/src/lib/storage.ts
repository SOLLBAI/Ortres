import { Debouncer } from "@tanstack/react-pacer";
import * as Equal from "effect/Equal";
import type { PersistStorage, StorageValue } from "zustand/middleware";

export interface StateStorage<R = unknown> {
  getItem: (name: string) => string | null | Promise<string | null>;
  setItem: (name: string, value: string) => R;
  removeItem: (name: string) => R;
}

export interface DeferredStorage<TValue> {
  getItem: (name: string) => string | null | Promise<string | null>;
  setItem: (name: string, value: TValue) => void;
  removeItem: (name: string) => void;
  flush: () => void;
}

export function createMemoryStorage(): StateStorage {
  const store = new Map<string, string>();
  return {
    getItem: (name) => store.get(name) ?? null,
    setItem: (name, value) => {
      store.set(name, value);
    },
    removeItem: (name) => {
      store.delete(name);
    },
  };
}

function isStateStorage(
  storage: Partial<StateStorage> | null | undefined,
): storage is StateStorage {
  return (
    storage !== null &&
    storage !== undefined &&
    typeof storage.getItem === "function" &&
    typeof storage.setItem === "function" &&
    typeof storage.removeItem === "function"
  );
}

export function resolveStorage(storage: Partial<StateStorage> | null | undefined): StateStorage {
  return isStateStorage(storage) ? storage : createMemoryStorage();
}

/** Applies only the entries `local` changed since `baseline` over what other tabs stored. */
export function mergeTabRecord<V>(
  stored: Readonly<Record<string, V>> | undefined,
  local: Readonly<Record<string, V>>,
  baseline: Readonly<Record<string, V>>,
): Record<string, V> {
  const merged: Record<string, V> = { ...stored };
  for (const key of new Set([...Object.keys(local), ...Object.keys(baseline)])) {
    if (Equal.equals(local[key], baseline[key])) continue;
    const value = local[key];
    if (value === undefined) delete merged[key];
    else merged[key] = value;
  }
  return merged;
}

type RecordFields = Record<string, Record<string, unknown>>;

/** Local storage for a store of keyed records that keeps the entries other tabs saved. */
export function createTabMergedStorage(options?: {
  /** Each companion entry is saved from the same tab as the source entry it describes. */
  readonly pairedFields?: ReadonlyArray<readonly [sourceField: string, companionField: string]>;
}): PersistStorage<RecordFields> & {
  /** Also drops an entry that only another tab saved, with the next write. */
  forget: (key: string) => void;
} {
  const memory = createMemoryStorage();
  const storage = () => (typeof window === "undefined" ? memory : window.localStorage);
  const parse = (text: unknown) =>
    typeof text === "string" ? (JSON.parse(text) as StorageValue<RecordFields> | null) : null;
  /** This tab's own state as of its last read or write; entries it still matches were not edited here. */
  let baseline: StorageValue<RecordFields> | null = null;
  let lastWrite: { text: string; value: StorageValue<RecordFields> } | null = null;
  /** Stored text without entries from other tabs. While it is still stored there is nothing to merge. */
  let ownText: string | null = null;
  const forgotten = new Set<string>();

  const readStored = (text: unknown) => {
    if (text === lastWrite?.text) return lastWrite?.value;
    try {
      return parse(text);
    } catch {
      return null;
    }
  };

  return {
    getItem: (name) => {
      baseline = null;
      ownText = null;
      let text: unknown = null;
      try {
        text = storage().getItem(name);
      } catch {}
      baseline = parse(text);
      if (typeof text === "string") ownText = text;
      return baseline;
    },
    setItem: (name, value) => {
      try {
        // A failed read or write leaves the baseline alone, so the next change saves this one too.
        const storedText = storage().getItem(name);
        const own = storedText === ownText;
        if (!own && forgotten.size === 0 && baseline && Equal.equals(baseline, value)) return;
        const stored = own ? null : readStored(storedText);
        const merges = stored?.version === value.version;
        const state: RecordFields = { ...value.state };
        if (stored && merges) {
          for (const [field, local] of Object.entries(value.state)) {
            state[field] = mergeTabRecord(
              stored.state[field],
              local,
              baseline?.state[field] ?? {},
            );
            for (const key of forgotten) {
              if (!(key in local)) delete state[field][key];
            }
          }
          for (const [sourceField, companionField] of options?.pairedFields ?? []) {
            const local = value.state[sourceField] ?? {};
            const previous = baseline?.state[sourceField] ?? {};
            const companion = (state[companionField] ??= {});
            for (const key of new Set([
              ...Object.keys(state[sourceField] ?? {}),
              ...Object.keys(previous),
            ])) {
              const changed = !Equal.equals(local[key], previous[key]);
              const paired = (changed ? value : stored).state[companionField]?.[key];
              if (companion[key] === paired) continue;
              if (!changed && Equal.equals(local[key], stored.state[sourceField]?.[key])) continue;
              if (paired === undefined) delete companion[key];
              else companion[key] = paired;
            }
          }
        }
        const merged = { ...value, state };
        const text = JSON.stringify(merged);
        if (text !== storedText) storage().setItem(name, text);
        lastWrite = { text, value: merged };
        ownText = merges ? null : text;
        baseline = value;
        forgotten.clear();
      } catch {}
    },
    removeItem: (name) => {
      baseline = null;
      ownText = null;
      try {
        storage().removeItem(name);
      } catch {}
    },
    forget: (key) => {
      forgotten.add(key);
    },
  };
}

export function createDeferredStorage<TValue>(
  baseStorage: Partial<StateStorage> | null | undefined,
  serialize: (value: TValue) => string,
  debounceMs: number = 300,
): DeferredStorage<TValue> {
  const resolvedStorage = resolveStorage(baseStorage);
  const debouncedSetItem = new Debouncer(
    (name: string, value: TValue) => {
      resolvedStorage.setItem(name, serialize(value));
    },
    { wait: debounceMs },
  );

  return {
    getItem: (name) => resolvedStorage.getItem(name),
    setItem: (name, value) => {
      debouncedSetItem.maybeExecute(name, value);
    },
    removeItem: (name) => {
      debouncedSetItem.cancel();
      // cancel() leaves the captured value in Pacer's lastArgs.
      debouncedSetItem.reset();
      resolvedStorage.removeItem(name);
    },
    flush: () => {
      debouncedSetItem.flush();
    },
  };
}
