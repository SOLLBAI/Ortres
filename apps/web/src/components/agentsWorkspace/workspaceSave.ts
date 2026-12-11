/** Quiet time a change waits for before it is saved. */
export const SAVE_WAIT_MS = 1_500;
/** Longest a pending change can wait while state keeps changing, so a run still saves. */
export const SAVE_MAX_WAIT_MS = 5_000;

export interface WorkspaceSaveScheduler {
  /** Ask for a save. Debounced, but never delayed past `maxWaitMs` while changes keep coming. */
  schedule(): void;
  /** Save now if a save is pending. */
  flush(): void;
  /** Drop a pending save without running it. */
  dispose(): void;
}

/**
 * Trailing debounce with a max wait. A pure debounce restarted on every change never fires while
 * the 550 ms orchestration tick keeps producing state, which lost a whole run on reload.
 */
export function createWorkspaceSaveScheduler(
  save: () => void,
  options: {
    readonly waitMs?: number;
    readonly maxWaitMs?: number;
    readonly now?: () => number;
  } = {},
): WorkspaceSaveScheduler {
  const waitMs = options.waitMs ?? SAVE_WAIT_MS;
  const maxWaitMs = options.maxWaitMs ?? SAVE_MAX_WAIT_MS;
  const now = options.now ?? (() => Date.now());
  let timer: ReturnType<typeof setTimeout> | null = null;
  let firstPendingAt: number | null = null;

  const clearTimer = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  const run = () => {
    clearTimer();
    firstPendingAt = null;
    save();
  };
  const arm = (delayMs: number) => {
    clearTimer();
    timer = setTimeout(run, Math.max(0, delayMs));
  };

  return {
    schedule() {
      const at = now();
      if (firstPendingAt === null) firstPendingAt = at;
      const elapsed = at - firstPendingAt;
      if (elapsed >= maxWaitMs) {
        run();
        return;
      }
      arm(Math.min(waitMs, maxWaitMs - elapsed));
    },
    flush() {
      if (firstPendingAt !== null) run();
    },
    dispose() {
      clearTimer();
      firstPendingAt = null;
    },
  };
}

/** Ids of the requests still running and the tasks still queued or running. */
export function workOutIds(state: {
  readonly groupRequests?: ReadonlyArray<{ readonly id: string; readonly status: string }>;
  readonly tasks: ReadonlyArray<{ readonly id: string; readonly status: string }>;
}): ReadonlySet<string> {
  const ids = new Set<string>();
  for (const request of state.groupRequests ?? [])
    if (request.status === "running") ids.add(request.id);
  for (const task of state.tasks) {
    if (task.status === "running" || task.status === "queued") ids.add(task.id);
  }
  return ids;
}

/**
 * Whether some work that was out is out no longer: a member finished, failed or stopped. The
 * server refuses a hand-off to a member it still sees as busy, and the manager is woken by that
 * very reply, so this change is saved at once instead of after the debounce (#772).
 */
export function workSettled(before: ReadonlySet<string>, after: ReadonlySet<string>): boolean {
  for (const id of before) if (!after.has(id)) return true;
  return false;
}
