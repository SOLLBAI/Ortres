export const THREAD_SNAPSHOT_IDLE_TTL_MS = 5 * 60_000;

/**
 * How long a page's data stays warm after its last reader unmounts: lists, live subscriptions
 * and preview text that a quick return can show without a server read.
 */
export const PAGE_DATA_IDLE_TTL_MS = 5 * 60_000;
