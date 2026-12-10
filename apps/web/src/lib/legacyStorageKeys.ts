const LEGACY_PREFIX = "t3code:";
const PREFIX = "ortres:";

/**
 * Browser storage keys moved from `t3code:` to `ortres:`. Before anything reads storage, each old
 * key is copied to its new name (an existing new value wins) and removed, so settings, drafts and
 * panel sizes saved by earlier builds carry over. IndexedDB database names are not renamed.
 */
export function migrateLegacyStorageKeys(storage: Storage | null): number {
  if (storage === null) return 0;
  let moved = 0;
  try {
    const legacyKeys: string[] = [];
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (key?.startsWith(LEGACY_PREFIX)) legacyKeys.push(key);
    }
    for (const key of legacyKeys) {
      const value = storage.getItem(key);
      const next = `${PREFIX}${key.slice(LEGACY_PREFIX.length)}`;
      if (value !== null && storage.getItem(next) === null) storage.setItem(next, value);
      storage.removeItem(key);
      moved += 1;
    }
  } catch {
    // Storage blocked or full: old values stay where they are and the app starts with defaults.
  }
  return moved;
}

if (typeof window !== "undefined") {
  migrateLegacyStorageKeys(window.localStorage);
  migrateLegacyStorageKeys(window.sessionStorage);
}
