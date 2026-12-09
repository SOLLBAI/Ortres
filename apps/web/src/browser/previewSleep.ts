/** How many hidden or shown guests may stay live before the least recently shown one sleeps. */
export const PREVIEW_MAX_LIVE_TABS = 4;
/** How often idle tabs are checked; a tab sleeps at most this long after its timeout. */
export const PREVIEW_SLEEP_CHECK_INTERVAL_MS = 30_000;

export interface PreviewSleepCandidate {
  readonly id: string;
  /** On screen in a panel, the floating player or a picture-in-picture window. */
  readonly shown: boolean;
  /** Audible, capturing, driven by a person or agent, or mid-navigation; never put to sleep. */
  readonly pinned: boolean;
  /** Its thread runs an agent turn; kept awake except under memory pressure. */
  readonly agentActive: boolean;
  readonly asleep: boolean;
  readonly lastShownAt: number;
}

export interface PreviewSleepPolicy {
  readonly now: number;
  /** Null never sleeps a tab for being idle; the live cap still applies. */
  readonly idleTimeoutMs: number | null;
  readonly maxLiveTabs: number;
  /** Puts every hidden tab to sleep at once, as under memory pressure. */
  readonly sleepAllHidden?: boolean;
}

/**
 * Picks the tabs that should be asleep. A sleeping tab stays asleep until it is shown again,
 * so freeing a live slot never reloads a page nobody asked for.
 */
export function selectPreviewTabsToSleep(
  candidates: ReadonlyArray<PreviewSleepCandidate>,
  policy: PreviewSleepPolicy,
): ReadonlySet<string> {
  const sleepAllHidden = policy.sleepAllHidden === true;
  const asleep = new Set<string>();
  const awake: PreviewSleepCandidate[] = [];
  let keptLive = 0;
  for (const candidate of candidates) {
    if (candidate.shown) {
      keptLive += 1;
      continue;
    }
    if (candidate.asleep) {
      asleep.add(candidate.id);
      continue;
    }
    if (candidate.pinned || (candidate.agentActive && !sleepAllHidden)) {
      keptLive += 1;
      continue;
    }
    const idle =
      policy.idleTimeoutMs !== null && policy.now - candidate.lastShownAt >= policy.idleTimeoutMs;
    if (sleepAllHidden || idle) asleep.add(candidate.id);
    else awake.push(candidate);
  }
  const budget = Math.max(0, policy.maxLiveTabs - keptLive);
  const byRecency = awake.toSorted(
    (left, right) => right.lastShownAt - left.lastShownAt || compareIds(left.id, right.id),
  );
  for (const candidate of byRecency.slice(budget)) asleep.add(candidate.id);
  return asleep;
}

const compareIds = (left: string, right: string) => (left < right ? -1 : left > right ? 1 : 0);

/** Minutes from settings; zero turns idle sleep off. */
export function previewIdleTimeoutMs(minutes: number): number | null {
  return minutes > 0 ? minutes * 60_000 : null;
}
