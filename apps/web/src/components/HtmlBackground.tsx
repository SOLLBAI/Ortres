import { useEffect, useRef, useSyncExternalStore } from "react";

import { useActiveSchemeId } from "../hooks/useActiveScheme";
import { loadHtmlBackgrounds, useHtmlBackground } from "../htmlBackgroundStore";
import { getCustomThemes, subscribeToCustomThemes } from "../themePalette";

const SANDBOX_CSP =
  "default-src 'none'; img-src data: blob: https:; media-src data: blob: https:; style-src 'unsafe-inline' https:; script-src 'unsafe-inline' 'unsafe-eval' blob: https:; font-src data: https:; connect-src https:; worker-src blob: https:;";

/**
 * Injected before the user's markup. The iframe never receives real pointer events (the app owns
 * them), so the page forwards coordinates and this shim re-dispatches them inside the document.
 */
const POINTER_SHIM = `<script>
(function () {
  function fire(target, type, x, y) {
    var init = { clientX: x, clientY: y, bubbles: true, cancelable: true, view: window };
    var event;
    try {
      event = new PointerEvent(type, init);
    } catch (_error) {
      event = new MouseEvent(type, init);
    }
    target.dispatchEvent(event);
  }
  window.addEventListener("message", function (message) {
    var data = message.data;
    if (!data || data.type !== "t3bg:pointer") return;
    var target = document.elementFromPoint(data.x, data.y) || document.body;
    if (!target) return;
    fire(target, "mousemove", data.x, data.y);
    fire(target, "pointermove", data.x, data.y);
  });
})();
</script>`;

const HEAD_INJECTION = `<meta http-equiv="Content-Security-Policy" content="${SANDBOX_CSP}">${POINTER_SHIM}`;

function prepareDocument(html: string): string {
  if (/<head[^>]*>/i.test(html)) {
    return html.replace(/<head[^>]*>/i, (match) => `${match}${HEAD_INJECTION}`);
  }
  if (/<html[^>]*>/i.test(html)) {
    return html.replace(/<html[^>]*>/i, (match) => `${match}<head>${HEAD_INJECTION}</head>`);
  }
  return `${HEAD_INJECTION}${html}`;
}

export function HtmlBackground() {
  const schemeId = useActiveSchemeId();
  const setting = useHtmlBackground(schemeId);
  const customScheme = useSyncExternalStore(
    subscribeToCustomThemes,
    () => schemeId !== null && getCustomThemes().some((theme) => theme.id === schemeId),
    () => false,
  );
  const frameRef = useRef<HTMLIFrameElement | null>(null);
  // Standard schemes are always their default look; only a custom scheme may carry a background.
  const active = setting?.enabled === true && customScheme;
  const imageBackground = setting?.kind === "image";

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- hydrates the background store from IndexedDB on mount
  useEffect(() => {
    void loadHtmlBackgrounds(schemeId);
  }, [schemeId]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- marks the document so app surfaces go transparent behind the iframe
  useEffect(() => {
    if (!active) return;
    document.documentElement.dataset.htmlBackground = "true";
    return () => {
      delete document.documentElement.dataset.htmlBackground;
    };
  }, [active]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- forwards pointer input into the sandboxed iframe
  useEffect(() => {
    if (!active || imageBackground) return;
    let lastSentAt = 0;
    const onPointerMove = (event: PointerEvent) => {
      const now = performance.now();
      if (now - lastSentAt < 33) return;
      lastSentAt = now;
      frameRef.current?.contentWindow?.postMessage(
        { type: "t3bg:pointer", x: event.clientX, y: event.clientY },
        "*",
      );
    };
    window.addEventListener("pointermove", onPointerMove, { passive: true });
    return () => window.removeEventListener("pointermove", onPointerMove);
  }, [active, imageBackground]);

  if (!active || setting === null) return null;

  const style = {
    opacity: setting.opacity,
    filter: "blur(var(--theme-effects-blur, 0px))",
  };

  if (imageBackground) {
    return (
      <img
        alt=""
        aria-hidden
        draggable={false}
        src={setting.html}
        className="pointer-events-none fixed inset-0 z-0 size-full border-0 object-cover"
        style={style}
      />
    );
  }

  return (
    <iframe
      ref={frameRef}
      aria-hidden
      tabIndex={-1}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      srcDoc={prepareDocument(setting.html)}
      className="pointer-events-none fixed inset-0 z-0 size-full border-0"
      style={style}
    />
  );
}
