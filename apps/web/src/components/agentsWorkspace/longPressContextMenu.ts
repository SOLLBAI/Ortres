const timers = new WeakMap<EventTarget, ReturnType<typeof setTimeout>>();
const suppressedClicks = new WeakSet<EventTarget>();

/**
 * Opens a row's context menu after a touch long-press. Touch browsers also raise `contextmenu` on
 * a long press, so a native handler can call this; pointer events keep it working where they don't.
 * The click that ends the press is swallowed with `consumeLongPress`.
 */
export function startLongPress(
  event: {
    readonly pointerType: string;
    readonly currentTarget: EventTarget;
    readonly clientX: number;
    readonly clientY: number;
  },
  open: (position: { readonly x: number; readonly y: number }) => void,
): void {
  if (event.pointerType !== "touch") return;
  cancelLongPress(event);
  const target = event.currentTarget;
  const x = event.clientX;
  const y = event.clientY;
  timers.set(
    target,
    setTimeout(() => {
      timers.delete(target);
      suppressedClicks.add(target);
      open({ x, y });
    }, 500),
  );
}

export function cancelLongPress(event: { readonly currentTarget: EventTarget }): void {
  const timer = timers.get(event.currentTarget);
  if (timer !== undefined) {
    clearTimeout(timer);
    timers.delete(event.currentTarget);
  }
}

/** True when the click is the release of a long press that already opened the menu. */
export function consumeLongPress(target: EventTarget): boolean {
  const suppressed = suppressedClicks.has(target);
  if (suppressed) suppressedClicks.delete(target);
  return suppressed;
}
