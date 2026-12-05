import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { observeResize } from "~/lib/observeResize";

/** How close to an edge still counts as being there, so a pixel of rounding does not matter. */
const EDGE_PX = 48;

export interface ChatScrollEdges {
  readonly atTop: boolean;
  readonly atBottom: boolean;
}

export function chatScrollEdges(element: {
  readonly scrollTop: number;
  readonly scrollHeight: number;
  readonly clientHeight: number;
}): ChatScrollEdges {
  return {
    atTop: element.scrollTop <= EDGE_PX,
    atBottom: element.scrollHeight - element.scrollTop - element.clientHeight <= EDGE_PX,
  };
}

/** How many messages the log renders at first, and how many more each scroll to the top adds. */
export const CHAT_PAGE = 40;

/**
 * The first message the log renders: the latest `shown` of `count`, so a long chat mounts only
 * what the reader can reach without scrolling up.
 */
export function chatWindowStart(count: number, shown: number): number {
  return Math.max(0, count - shown);
}

/**
 * Messenger-style scrolling: opens at the latest message, follows new ones while the reader is at
 * the bottom (or sent it), else counts unseen ones for a "jump to latest" arrow. Only the latest
 * messages render; reaching the top renders the page before them without moving the view.
 */
export function useChatScroll(input: { readonly count: number; readonly lastIsOwn: boolean }) {
  const [element, setElement] = useState<HTMLDivElement | null>(null);
  const [edges, setEdges] = useState<ChatScrollEdges>({ atTop: true, atBottom: true });
  const [unseen, setUnseen] = useState(0);
  const atBottomRef = useRef(true);
  const seenCount = useRef<number | null>(null);
  const [shown, setShown] = useState(CHAT_PAGE);
  const start = chatWindowStart(input.count, shown);
  const startRef = useRef(start);
  // Distance from the bottom before older messages were added above, to keep the view in place.
  const keepFromBottom = useRef<number | null>(null);
  const jumpToTop = useRef(false);
  const renderedShown = useRef(shown);

  const showEarlier = () => {
    if (element === null || startRef.current === 0 || keepFromBottom.current !== null) return;
    keepFromBottom.current = element.scrollHeight - element.scrollTop;
    setShown((current) => current + CHAT_PAGE);
  };

  const scrollTo = (where: "top" | "bottom", behavior: ScrollBehavior = "smooth") => {
    if (element === null) return;
    if (where === "top" && startRef.current > 0) {
      // The first message is not rendered yet: render them all, then scroll once they are laid out.
      jumpToTop.current = true;
      setShown(input.count);
      return;
    }
    element.scrollTo({ top: where === "top" ? 0 : element.scrollHeight, behavior });
    if (where === "bottom") setUnseen(0);
  };

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the window start is read by DOM scroll handlers
  useLayoutEffect(() => {
    startRef.current = start;
  }, [start]);

  // Older messages were just rendered above: put the reader back where they were, before paint.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- adding messages above moves the DOM scroll position
  useLayoutEffect(() => {
    if (element === null || renderedShown.current === shown) return;
    renderedShown.current = shown;
    if (jumpToTop.current) {
      jumpToTop.current = false;
      keepFromBottom.current = null;
      element.scrollTo({ top: 0, behavior: "instant" });
      return;
    }
    if (keepFromBottom.current === null) return;
    element.scrollTo({ top: element.scrollHeight - keepFromBottom.current, behavior: "instant" });
    keepFromBottom.current = null;
  }, [element, shown]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- scroll position lives in the DOM; the arrows mirror it
  useEffect(() => {
    if (element === null) return;
    const update = () => {
      const next = chatScrollEdges(element);
      atBottomRef.current = next.atBottom;
      setEdges((current) =>
        current.atTop === next.atTop && current.atBottom === next.atBottom ? current : next,
      );
      if (next.atBottom) {
        setUnseen(0);
        // Back at the latest messages, the log drops what was loaded above to stay light.
        // Not when the whole log fits: trimming would only load the page back.
        if (!next.atTop && keepFromBottom.current === null && !jumpToTop.current) {
          setShown((current) => (current > CHAT_PAGE ? CHAT_PAGE : current));
        }
      }
      if (next.atTop && startRef.current > 0 && keepFromBottom.current === null) {
        keepFromBottom.current = element.scrollHeight - element.scrollTop;
        setShown((current) => current + CHAT_PAGE);
      }
    };
    update();
    element.addEventListener("scroll", update, { passive: true });
    const stopObserving = observeResize(element, update);
    // Markdown answers finish laying out after they mount and make the log taller. A reader who
    // was at the bottom stays there, like a messenger; one reading older messages is not moved.
    const content = new MutationObserver(() => {
      if (atBottomRef.current) element.scrollTo({ top: element.scrollHeight, behavior: "instant" });
      update();
    });
    content.observe(element, { childList: true, subtree: true, characterData: true });
    return () => {
      element.removeEventListener("scroll", update);
      stopObserving();
      content.disconnect();
    };
  }, [element]);

  // Runs before paint so opening the chat never flashes the oldest messages first.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- new messages move the DOM scroll position
  useLayoutEffect(() => {
    if (element === null) return;
    const previous = seenCount.current;
    seenCount.current = input.count;
    if (previous === null) {
      element.scrollTo({ top: element.scrollHeight, behavior: "instant" });
      return;
    }
    const added = input.count - previous;
    if (added <= 0) return;
    if (atBottomRef.current || input.lastIsOwn) {
      element.scrollTo({ top: element.scrollHeight, behavior: "smooth" });
      setUnseen(0);
    } else {
      setUnseen((current) => current + added);
      // A reader looking at older messages keeps them: the window grows instead of sliding.
      setShown((current) => current + added);
    }
  }, [element, input.count, input.lastIsOwn]);

  return { attach: setElement, edges, unseen, scrollTo, start, showEarlier };
}
