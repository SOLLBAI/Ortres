import * as Schema from "effect/Schema";

import { NonNegativeInt } from "./baseSchemas.ts";

/**
 * Poll bookkeeping every list answer carries. `version` names the snapshot the answer belongs to;
 * a caller sends it back as `since` so an unchanged poll can be answered without rows.
 */
export const ListPollMetadata = Schema.Struct({
  version: NonNegativeInt,
  /** True when the caller's `since` already named this snapshot. */
  notModified: Schema.Boolean,
  /** Minimum delay before the next poll, in milliseconds. */
  intervalMs: NonNegativeInt,
  /** Validator for the underlying host read, when the host supplies one. */
  etag: Schema.optional(Schema.String),
});
export type ListPollMetadata = typeof ListPollMetadata.Type;

/** The default cadence for a visible list; hosts may ask for a slower one. */
export const LIST_POLL_INTERVAL_MS = 60_000;
