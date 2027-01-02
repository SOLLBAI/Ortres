import {
  makeThreadTriageOutboxStore,
  ThreadTriageOutboxStorageError,
} from "@ortres/client-runtime/platform";
import * as Effect from "effect/Effect";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

const KEY = "ortres:thread-triage-outbox";

const storageChanges = Stream.callback<void>((queue) => {
  const listener = (event: StorageEvent) => {
    if (event.key === KEY || event.key === null) Queue.offerUnsafe(queue, undefined);
  };
  return Effect.acquireRelease(
    Effect.sync(() => {
      window.addEventListener("storage", listener);
      return listener;
    }),
    () => Effect.sync(() => window.removeEventListener("storage", listener)),
  ).pipe(Effect.asVoid);
});

/** In localStorage, so tabs share it and clearing the environment cache keeps unsynced changes. */
export const browserThreadTriageOutboxStore = makeThreadTriageOutboxStore(
  (next) =>
    Effect.try({
      try: () => {
        const value = next(window.localStorage.getItem(KEY));
        if (value !== null) window.localStorage.setItem(KEY, value);
      },
      catch: (cause) => new ThreadTriageOutboxStorageError({ cause }),
    }),
  storageChanges,
);
