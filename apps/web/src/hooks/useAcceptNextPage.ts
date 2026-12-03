import { useState } from "react";

/**
 * Marks the next data change as the answer to a user's "Load more". The page calls `requestNext`
 * in the click handler; the following render that carries new data (or the end of the pending
 * read) consumes it. No effect or timer is involved, so a slow page cannot leave the list holding
 * rows the reader explicitly asked for.
 */
export function useAcceptNextPage<T>(
  data: T,
  pending: boolean,
  isEqual: (left: T, right: T) => boolean = Object.is,
): {
  readonly acceptNew: boolean;
  readonly requestNext: () => void;
} {
  const [request, setRequest] = useState<{
    readonly data: T;
    readonly pendingSeen: boolean;
  } | null>(null);
  let acceptNew = false;
  if (request !== null) {
    if (!isEqual(request.data, data)) {
      acceptNew = true;
      setRequest(null);
    } else if (pending && !request.pendingSeen) {
      setRequest({ data: request.data, pendingSeen: true });
    } else if (!pending && request.pendingSeen) {
      setRequest(null);
    }
  }
  return {
    acceptNew,
    requestNext: () => setRequest({ data, pendingSeen: pending }),
  };
}
