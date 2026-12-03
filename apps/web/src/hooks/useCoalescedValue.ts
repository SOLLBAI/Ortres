import { useEffect, useRef, useState } from "react";

/**
 * Holds a fast-changing value still for one short window, then commits the latest value once.
 * A change to `resetKey` (a new filter, page or explicit refresh) bypasses the wait.
 */
export function useCoalescedValue<T>(
  value: T,
  options: {
    readonly delayMs?: number;
    readonly resetKey?: string;
    readonly isEqual?: (left: T, right: T) => boolean;
    /** Coalescing starts once the first real value is ready; before that values pass through. */
    readonly ready?: boolean;
    /** Commit the next value at once, e.g. the page the reader just asked for. */
    readonly bypass?: boolean;
  } = {},
): T {
  const {
    delayMs = 400,
    resetKey = "",
    isEqual = Object.is,
    ready = true,
    bypass = false,
  } = options;
  const [state, setState] = useState<{
    readonly resetKey: string;
    readonly value: T;
    readonly started: boolean;
  }>({
    resetKey,
    value,
    started: ready,
  });
  const latest = useRef(value);
  const equal = useRef(isEqual);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keeps the pending timer pointed at the latest value
  useEffect(() => {
    latest.current = value;
  }, [value]);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keeps the comparison current without restarting the timer
  useEffect(() => {
    equal.current = isEqual;
  }, [isEqual]);

  if (state.resetKey !== resetKey) {
    setState({ resetKey, value, started: ready });
  } else if (!state.started && ready) {
    setState({ resetKey, value, started: true });
  }
  let current = state.resetKey === resetKey ? state : { resetKey, value, started: ready };
  if (bypass && current.started && !isEqual(current.value, value)) {
    current = { resetKey, value, started: true };
    setState(current);
  }
  const shown = current.started ? current.value : value;

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- timer coalesces a burst of list updates into one commit
  useEffect(() => {
    if (equal.current(shown, value)) {
      if (timer.current !== null) {
        clearTimeout(timer.current);
        timer.current = null;
      }
      return;
    }
    if (timer.current !== null) return;
    timer.current = setTimeout(() => {
      timer.current = null;
      setState({ resetKey, value: latest.current, started: true });
    }, delayMs);
  }, [delayMs, resetKey, shown, value]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- clears the coalescing timer on unmount
  useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current);
    },
    [],
  );

  return shown;
}
