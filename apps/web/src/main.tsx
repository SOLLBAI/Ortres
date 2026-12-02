import React from "react";
import ReactDOM from "react-dom/client";

import "@fontsource-variable/inter";
import "./index.css";

import { trackKeyboardLayout } from "./keyboardLayout";
import { startAppServices } from "./appInit";
import { AppRoot } from "./AppRoot";
import { loadHtmlBackgrounds } from "./htmlBackgroundStore";
import { whenLocaleReady } from "./i18n/runtime";
import { chunkLoadState } from "./lib/chunkReloadGuard";

const stopTrackingKeyboardLayout = trackKeyboardLayout();
import.meta.hot?.dispose(stopTrackingKeyboardLayout);

const router = startAppServices();

const app = <AppRoot router={router} />;

// A broken theme preference must not block the app; the background store then uses the default
// scheme key, and the app surfaces its normal theme fallback.
const startupSchemeId =
  typeof document === "undefined" ? null : (document.documentElement?.dataset.themeId ?? null);

export const startup = Promise.all([
  router.load().then(whenLocaleReady),
  // Read the backdrop before the first render: mounting it later leaves a frame of the wrong
  // background and lets a slow IndexedDB read race the settings UI and the editor.
  loadHtmlBackgrounds(startupSchemeId),
])
  .then(() => {
    // Route chunk failures resolve router.load() and surface later through the error boundary.
    if (chunkLoadState.reloadScheduled) return;
    ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
      <React.StrictMode>{app}</React.StrictMode>,
    );
  })
  .catch((error: unknown) => {
    if (chunkLoadState.reloadScheduled) return;
    throw error;
  });
