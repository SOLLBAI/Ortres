import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useGT } from "gt-react";

import { useActiveSchemeId } from "../hooks/useActiveScheme";
import {
  loadHtmlBackgrounds,
  useHtmlBackground,
  useHtmlBackgroundLoadState,
} from "../htmlBackgroundStore";
import { getCustomThemes, subscribeToCustomThemes } from "../themePalette";
import { toastManager } from "./ui/toast";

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
  const gt = useGT();
  const schemeId = useActiveSchemeId();
  const setting = useHtmlBackground(schemeId);
  const loadState = useHtmlBackgroundLoadState();
  const customScheme = useSyncExternalStore(
    subscribeToCustomThemes,
    () => schemeId !== null && getCustomThemes().some((theme) => theme.id === schemeId),
    () => false,
  );
  const frameRef = useRef<HTMLIFrameElement | null>(null);
  const reportedFailureRef = useRef<string | null>(null);
  const [readyKey, setReadyKey] = useState<string | null>(null);
  const [failedKey, setFailedKey] = useState<string | null>(null);

  // A stored value only reloads the frame when its content changes, not when its opacity does.
  const settingKey =
    setting === null
      ? null
      : `${setting.revision ?? setting.updatedAt}\u0000${setting.name}\u0000${setting.kind ?? "html"}`;
  const invalid =
    setting !== null && (typeof setting.html !== "string" || setting.html.length === 0);
  // Standard schemes are always their default look; only a custom scheme may carry a background.
  const active = setting?.enabled === true && customScheme && !invalid;
  const failed = failedKey !== null && failedKey === settingKey;
  // App surfaces stay opaque until the iframe or image has painted, so a slow decode cannot show
  // a blank frame through a transparent shell.
  const backgroundReady = active && !failed && readyKey === settingKey;
  const imageBackground = setting?.kind === "image";

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- hydrates the background store when the app did not preload it
  useEffect(() => {
    void loadHtmlBackgrounds(schemeId);
  }, [schemeId]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- reports a permanently broken source once per selection
  useEffect(() => {
    if (!customScheme) return;
    const failure =
      loadState.status === "error" ? "store" : invalid ? "invalid" : failed ? "source" : null;
    if (failure === null) return;
    const key = `${failure}:${settingKey ?? ""}`;
    if (reportedFailureRef.current === key) return;
    reportedFailureRef.current = key;
    toastManager.add({
      type: "error",
      title: gt("Custom background unavailable"),
      description:
        failure === "store"
          ? gt("The saved background could not be loaded. Showing the default background.")
          : gt("The background could not be displayed. Showing the default background."),
    });
  }, [customScheme, failed, gt, invalid, loadState.status, settingKey]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- marks the document so app surfaces go transparent behind the painted iframe
  useEffect(() => {
    if (!backgroundReady) return;
    document.documentElement.dataset.htmlBackground = "true";
    return () => {
      delete document.documentElement.dataset.htmlBackground;
    };
  }, [backgroundReady]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- forwards pointer input into the sandboxed iframe
  useEffect(() => {
    if (!backgroundReady || imageBackground) return;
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
  }, [backgroundReady, imageBackground]);

  if (
    loadState.status !== "ready" ||
    !active ||
    setting === null ||
    settingKey === null ||
    failed
  ) {
    return null;
  }

  const style = {
    opacity: setting.opacity,
    filter: "blur(var(--theme-effects-blur, 0px))",
  };
  const markReady = () => {
    const key = settingKey;
    // Let the frame paint before the app shell turns transparent over it.
    requestAnimationFrame(() => setReadyKey(key));
  };
  const markFailed = () => setFailedKey(settingKey);

  if (imageBackground) {
    return (
      <img
        key={settingKey}
        alt=""
        aria-hidden
        draggable={false}
        src={setting.html}
        onLoad={markReady}
        onError={markFailed}
        className="pointer-events-none fixed inset-0 z-0 size-full border-0 object-cover"
        style={style}
      />
    );
  }

  return (
    <iframe
      key={settingKey}
      ref={frameRef}
      aria-hidden
      tabIndex={-1}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      srcDoc={prepareDocument(setting.html)}
      onLoad={markReady}
      onError={markFailed}
      className="pointer-events-none fixed inset-0 z-0 size-full border-0"
      style={style}
    />
  );
}
