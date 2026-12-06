import { useEffect, useRef, useState } from "react";

/** How long the content area stays blank between two member sessions, at most. */
const SESSION_OPEN_MS = 120;

/**
 * A deliberate short blank while the main pane moves from one member's session to another. The
 * timer is replaced on every switch, so rapid A→B→A clicks settle on the last session without
 * queued blank states from earlier clicks. Opening the first session or leaving the view clears it.
 */
export function useSessionOpening() {
  const [opening, setOpening] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clear = () => {
    if (timer.current !== null) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    setOpening(false);
  };

  const begin = () => {
    if (timer.current !== null) clearTimeout(timer.current);
    setOpening(true);
    timer.current = setTimeout(() => {
      timer.current = null;
      setOpening(false);
    }, SESSION_OPEN_MS);
  };

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- Clears the pending switch timer on unmount.
  useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current);
    },
    [],
  );

  return { opening, begin, clear };
}
