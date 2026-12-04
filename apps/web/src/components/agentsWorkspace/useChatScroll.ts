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

/**
 * Messenger-style scrolling for a chat log: it opens at the latest message, follows new messages
 * while the reader is at the bottom (or when they sent the message), and otherwise counts the
 * messages they have not seen so a "jump to latest" arrow can show them.
 */
export function useChatScroll(input: { readonly count: number; readonly lastIsOwn: boolean }) {
  const [element, setElement] = useState<HTMLDivElement | null>(null);
  const [edges, setEdges] = useState<ChatScrollEdges>({ atTop: true, atBottom: true });
  const [unseen, setUnseen] = useState(0);
  const atBottomRef = useRef(true);
  const seenCount = useRef<number | null>(null);

  const scrollTo = (where: "top" | "bottom", behavior: ScrollBehavior = "smooth") => {
    if (element === null) return;
    element.scrollTo({ top: where === "top" ? 0 : element.scrollHeight, behavior });
    if (where === "bottom") setUnseen(0);
  };

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- scroll position lives in the DOM; the arrows mirror it
  useEffect(() => {
    if (element === null) return;
    const update = () => {
      const next = chatScrollEdges(element);
      atBottomRef.current = next.atBottom;
      setEdges((current) =>
        current.atTop === next.atTop && current.atBottom === next.atBottom ? current : next,
      );
      if (next.atBottom) setUnseen(0);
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
    }
  }, [element, input.count, input.lastIsOwn]);

  return { attach: setElement, edges, unseen, scrollTo };
}
