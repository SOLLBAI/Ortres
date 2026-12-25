import * as Effect from "effect/Effect";
import * as Semaphore from "effect/Semaphore";

/**
 * The marketplace state, `mcp.json` and the skill folders are one library. The marketplace, the
 * agent asset edits and ortresd (OrtresdWriteLeases.ts) all write it, so every write holds this:
 * a read-modify-write of a shared file cannot race another one and drop an entry.
 */
export const libraryWritePermit = Semaphore.makeUnsafe(1);

/** A file operation goes on after an interruption, so it keeps the permit until it is done. */
export const withLibraryWritePermit = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  libraryWritePermit.withPermits(1)(Effect.uninterruptible(effect));
