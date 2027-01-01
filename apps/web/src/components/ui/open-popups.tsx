import {
  type ComponentProps,
  createContext,
  type ReactNode,
  type RefObject,
  use,
  useEffect,
  useEffectEvent,
  useRef,
} from "react";

declare global {
  interface Window {
    CloseWatcher?: new () => { onclose: (() => void) | null; destroy: () => void };
  }
}

type PopupActionsRef = RefObject<{ close: () => void } | null>;

const PopupActionsContext = createContext<PopupActionsRef | null>(null);

export function PopupActionsProvider({
  value,
  children,
}: {
  value: PopupActionsRef;
  children: ReactNode;
}) {
  return <PopupActionsContext value={value}>{children}</PopupActionsContext>;
}

export function usePopupActionsRef(actionsRef: PopupActionsRef | undefined): PopupActionsRef {
  const localActionsRef = useRef<{ close: () => void } | null>(null);
  return actionsRef ?? localActionsRef;
}

const HISTORY_LAYER_KEY = "__ortresBackLayer";
let nextHistoryLayer = 0;

function watchHistoryBack(onBack: () => void): () => void {
  const layer = String(++nextHistoryLayer);
  const current = window.history.state;
  const base = current !== null && typeof current === "object" ? current : {};
  window.history.pushState({ ...base, [HISTORY_LAYER_KEY]: layer }, "");
  let active = true;
  const handlePopState = () => {
    if (!active) return;
    active = false;
    window.removeEventListener("popstate", handlePopState);
    onBack();
  };
  window.addEventListener("popstate", handlePopState);
  return () => {
    if (!active) return;
    active = false;
    window.removeEventListener("popstate", handlePopState);
    const state = window.history.state;
    if (
      state !== null &&
      typeof state === "object" &&
      (state as Record<string, unknown>)[HISTORY_LAYER_KEY] === layer
    ) {
      window.history.back();
    }
  };
}

/**
 * Runs `onBack` instead of leaving the page on the next Back, until the returned cleanup.
 * Uses CloseWatcher when the browser has it, otherwise one history entry that the Back consumes.
 */
export function watchBack(onBack: () => void): () => void {
  if (typeof window === "undefined") return () => {};
  const CloseWatcher = window.CloseWatcher;
  if (CloseWatcher) {
    const watcher = new CloseWatcher();
    watcher.onclose = () => onBack();
    return () => watcher.destroy();
  }
  return watchHistoryBack(onBack);
}

export function useCloseOnBack(open: boolean, close: () => void): void {
  const onBack = useEffectEvent(close);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- holds a browser Back watcher while the layer is open
  useEffect(() => (open ? watchBack(onBack) : undefined), [open]);
}

/** Rendered inside a dialog or popup. Takes `open` because a closing layer is still mounted. */
export function CloseOnBack({ open }: { open: boolean }): null {
  const actionsRef = use(PopupActionsContext);
  useCloseOnBack(open, () => actionsRef?.current?.close());
  return null;
}

export function renderWithCloseOnBack(props: ComponentProps<"div">, state: { open: boolean }) {
  return (
    <div {...props}>
      <CloseOnBack open={state.open} />
      {props.children}
    </div>
  );
}
