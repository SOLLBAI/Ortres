import { useState } from "react";

export interface StableListUpdates<T> {
  /** Rows in the order the reader last accepted, with updates applied in place. */
  readonly visible: ReadonlyArray<T>;
  /** Rows that arrived since; they wait for `apply` instead of jumping into the list. */
  readonly pendingCount: number;
  /** Bumped by `apply`, so a caller can tell an accepted batch from the same rows before it. */
  readonly revision: number;
  readonly apply: () => void;
}

/**
 * Keeps a polled list from moving under the reader. Existing rows update in place, removals drop
 * out, and genuinely new rows are counted until the reader asks for them. A change to `resetKey`
 * (filters, page, explicit refresh) accepts the current list at once.
 */
export function useStableListUpdates<T>(
  latest: ReadonlyArray<T>,
  keyOf: (item: T) => string,
  options: {
    readonly resetKey?: string;
    readonly ready?: boolean;
    readonly acceptNew?: boolean;
  } = {},
): StableListUpdates<T> {
  const { resetKey = "", ready = true, acceptNew = false } = options;
  const [state, setState] = useState<{
    readonly resetKey: string;
    readonly initialized: boolean;
    readonly keys: ReadonlyArray<string>;
    readonly revision: number;
  }>({ resetKey, initialized: false, keys: [], revision: 0 });
  const latestKeys = latest.map((item) => keyOf(item));
  const latestByKey = new Map(latest.map((item) => [keyOf(item), item] as const));

  let current = state;
  if (current.resetKey !== resetKey) {
    current = { resetKey, initialized: ready, keys: ready ? latestKeys : [], revision: 0 };
    setState(current);
  } else if (!current.initialized && ready) {
    current = { resetKey, initialized: true, keys: latestKeys, revision: current.revision };
    setState(current);
  }
  const keysChanged =
    current.keys.length !== latestKeys.length ||
    current.keys.some((key, index) => key !== latestKeys[index]);
  if (acceptNew && current.initialized && keysChanged) {
    current = {
      resetKey,
      initialized: true,
      keys: latestKeys,
      revision: current.revision + 1,
    };
    setState(current);
  }

  const visibleKeys = current.keys.filter((key) => latestByKey.has(key));
  const known = new Set(visibleKeys);
  const visible = visibleKeys.flatMap((key) => {
    const item = latestByKey.get(key);
    return item === undefined ? [] : [item];
  });
  const pendingCount = new Set(latestKeys.filter((key) => !known.has(key))).size;
  const apply = () => {
    setState({
      resetKey,
      initialized: true,
      keys: latestKeys,
      revision: current.revision + 1,
    });
  };

  return { visible, pendingCount, revision: current.revision, apply };
}
