const BASE_MS = 50;
const MAX_MS = 1_000;
const STREAMS_PER_STEP = 50;

/**
 * Every text snapshot carries the whole message, so hundreds of streams flushing every 50 ms
 * churn gigabytes of strings. The interval grows by 50 ms per 50 open streams, up to 1 s.
 */
export const acpTextFlushIntervalMs = (openStreams: number) =>
  Math.min(MAX_MS, BASE_MS * Math.max(1, Math.ceil(openStreams / STREAMS_PER_STEP)));
