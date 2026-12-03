export interface TrackedListDelta<Entry, Removed> {
  readonly version: number;
  readonly reset: boolean;
  readonly added: ReadonlyArray<Entry>;
  readonly updated: ReadonlyArray<Entry>;
  readonly removed: ReadonlyArray<Removed>;
}

export interface TrackedListSnapshot<Entry, Removed> {
  readonly version: number;
  readonly notModified: boolean;
  /** Full rows for a first read or a reset; empty when the caller already holds them. */
  readonly entries: ReadonlyArray<Entry>;
  readonly delta: TrackedListDelta<Entry, Removed>;
}

interface Snapshot<Entry, Removed> {
  readonly version: number;
  readonly entries: ReadonlyMap<string, { readonly entry: Entry; readonly removed: Removed }>;
  readonly order: ReadonlyArray<string>;
}

/** Enough for the lists a few clients keep open; one-off searches are the first to go. */
const MAX_TRACKED_LISTS = 32;

/**
 * Compares successive reads of one list and answers with only what changed. Snapshots are kept per
 * list key for a few versions so a poll that missed a tick still gets a delta rather than a reset.
 */
export class ListDeltaTracker<Entry, Removed> {
  /** Least recently read first, so the oldest key is the one evicted. */
  private readonly current = new Map<string, Snapshot<Entry, Removed>>();
  private readonly history = new Map<string, Map<number, Snapshot<Entry, Removed>>>();
  private readonly keyOf: (entry: Entry) => string;
  private readonly removedOf: (entry: Entry) => Removed;
  private readonly fingerprintOf: (entry: Entry) => string;
  private readonly historySize: number;
  private lastVersion: number;

  /**
   * Versions never repeat within a tracker. Callers persist them across server restarts, so a
   * process passes a `versionBase` past anything an earlier process issued (its start time) and a
   * `since` from before the restart misses and resets.
   */
  constructor(
    keyOf: (entry: Entry) => string,
    removedOf: (entry: Entry) => Removed,
    versionBase: number,
    fingerprintOf: (entry: Entry) => string = JSON.stringify,
    historySize = 8,
  ) {
    this.keyOf = keyOf;
    this.removedOf = removedOf;
    this.fingerprintOf = fingerprintOf;
    this.historySize = historySize;
    this.lastVersion = versionBase;
  }

  private snapshot(version: number, entries: ReadonlyArray<Entry>) {
    const byKey = new Map<string, { entry: Entry; removed: Removed }>();
    const order: string[] = [];
    for (const entry of entries) {
      const key = this.keyOf(entry);
      if (!byKey.has(key)) order.push(key);
      byKey.set(key, { entry, removed: this.removedOf(entry) });
    }
    return { version, entries: byKey, order } satisfies Snapshot<Entry, Removed>;
  }

  private deltaBetween(
    version: number,
    from: Snapshot<Entry, Removed> | undefined,
    to: Snapshot<Entry, Removed>,
  ): TrackedListDelta<Entry, Removed> {
    if (from === undefined) {
      return {
        version,
        reset: true,
        added: to.order.map((key) => to.entries.get(key)!.entry),
        updated: [],
        removed: [],
      };
    }
    const added: Entry[] = [];
    const updated: Entry[] = [];
    for (const key of to.order) {
      const next = to.entries.get(key)!;
      const previous = from.entries.get(key);
      if (previous === undefined) added.push(next.entry);
      else if (this.fingerprintOf(previous.entry) !== this.fingerprintOf(next.entry)) {
        updated.push(next.entry);
      }
    }
    const removed: Removed[] = [];
    for (const key of from.order) {
      if (!to.entries.has(key)) removed.push(from.entries.get(key)!.removed);
    }
    return { version, reset: false, added, updated, removed };
  }

  observe(
    key: string,
    entries: ReadonlyArray<Entry>,
    since: number | undefined,
  ): TrackedListSnapshot<Entry, Removed> {
    const previous = this.current.get(key);
    this.current.delete(key);
    if (previous !== undefined) this.current.set(key, previous);
    const next = this.snapshot(this.lastVersion + 1, entries);
    const changes = this.deltaBetween(next.version, previous, next);
    const changed =
      previous === undefined ||
      changes.added.length > 0 ||
      changes.updated.length > 0 ||
      changes.removed.length > 0;

    if (previous !== undefined && !changed) {
      const version = previous.version;
      if (since === undefined) {
        return {
          version,
          notModified: false,
          entries,
          delta: { version, reset: true, added: entries, updated: [], removed: [] },
        };
      }
      if (since === version) {
        return {
          version,
          notModified: true,
          entries: [],
          delta: { version, reset: false, added: [], updated: [], removed: [] },
        };
      }
      const from = this.history.get(key)?.get(since);
      if (from === undefined) {
        return {
          version,
          notModified: false,
          entries,
          delta: { version, reset: true, added: entries, updated: [], removed: [] },
        };
      }
      const delta = this.deltaBetween(version, from, previous);
      return {
        version,
        notModified: false,
        entries: delta.reset ? entries : [],
        delta,
      };
    }

    const version = ++this.lastVersion;
    this.current.set(key, next);
    for (const evicted of [...this.current.keys()].slice(0, -MAX_TRACKED_LISTS)) {
      this.current.delete(evicted);
      this.history.delete(evicted);
    }
    const versions = this.history.get(key) ?? new Map<number, Snapshot<Entry, Removed>>();
    versions.set(version, next);
    for (const old of [...versions.keys()].toSorted((a, b) => a - b).slice(0, -this.historySize)) {
      versions.delete(old);
    }
    this.history.set(key, versions);

    const from = since === undefined ? undefined : versions.get(since);
    const delta = this.deltaBetween(version, from, next);
    return {
      version,
      notModified: false,
      entries: delta.reset ? entries : [],
      delta,
    };
  }
}
