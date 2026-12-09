import type { WarmAtomEntry } from "@t3tools/client-runtime/state/atom-retention";

export interface WarmAtomGroup {
  readonly kind: string;
  readonly count: number;
  /** How long the longest-idle atom of this kind has been unread. */
  readonly oldestIdleMs: number;
  /** Time until the next atom of this kind is dropped. */
  readonly nextExpiryMs: number;
}

const KIND_SEGMENT = /^[a-z][a-z0-9-]*$/i;
const MAX_KIND_SEGMENTS = 4;

/**
 * The label's leading name segments, without the key that follows. Keys can hold paths and
 * asset URLs, which do not belong on a diagnostics screen.
 */
export function warmAtomKind(label: string | null): string {
  if (label === null) return "unlabelled";
  const segments: Array<string> = [];
  for (const segment of label.split(":")) {
    if (segments.length === MAX_KIND_SEGMENTS || !KIND_SEGMENT.test(segment)) break;
    segments.push(segment);
  }
  return segments.length === 0 ? "unlabelled" : segments.join(":");
}

export function groupWarmAtoms(
  entries: ReadonlyArray<WarmAtomEntry>,
  now: number,
): ReadonlyArray<WarmAtomGroup> {
  const groups = new Map<string, WarmAtomGroup>();
  for (const entry of entries) {
    const kind = warmAtomKind(entry.label);
    const idleMs = Math.max(0, now - (entry.expiresAt - entry.idleTtlMs));
    const expiryMs = Math.max(0, entry.expiresAt - now);
    const previous = groups.get(kind);
    groups.set(kind, {
      kind,
      count: (previous?.count ?? 0) + 1,
      oldestIdleMs: Math.max(previous?.oldestIdleMs ?? 0, idleMs),
      nextExpiryMs: Math.min(previous?.nextExpiryMs ?? Number.POSITIVE_INFINITY, expiryMs),
    });
  }
  return [...groups.values()].sort(
    (left, right) => right.count - left.count || left.kind.localeCompare(right.kind),
  );
}
