import { parseScopedThreadKey } from "@t3tools/client-runtime/environment";
import {
  AuthPreviewOperateScope,
  type DesktopPreviewBridge,
  type DesktopPreviewOpenLinkEvent,
  type EnvironmentId,
  FILL_PREVIEW_VIEWPORT,
} from "@t3tools/contracts";
import { useAtomValue } from "@effect/atom-react";
import { runAtomCommand } from "@t3tools/client-runtime/state/runtime";
import { threadRuntimeIsActive } from "@t3tools/client-runtime/state/models";
import { type ComponentProps, useEffect, useState } from "react";
import { useShallow } from "zustand/react/shallow";

import { primaryEnvironmentIdAtom } from "~/state/primaryEnvironment";

import { isElectron } from "~/env";
import { useClientSettings, useClientSettingsHydrated } from "~/hooks/useSettings";
import { useMemoryPressureLevel } from "~/lib/memoryPressure";
import { useDesktopHostedPreviewSessions } from "~/components/preview/usePreviewSession";
import {
  readActivePreviewSessions,
  type ThreadPreviewState,
  useActivePreviewSessions,
} from "~/previewStateStore";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { useQuietThreadShells } from "~/state/entities";
import { previewEnvironment } from "~/state/preview";
import { readPreviewTunnelUrl } from "~/state/previewTunnel";
import { useEnvironmentScope } from "~/state/session";

import { readPreviewAnnotationTheme } from "./annotationTheme";
import { useBrowserDefaults } from "./browserDefaults";
import { useBrowserPointerStore } from "./browserPointerStore";
import { useActiveBrowserRecordingTabIds } from "./browserRecording";
import { useBrowserSurfaceStore } from "./browserSurfaceStore";
import { HostedBrowserWebview } from "./HostedBrowserWebview";
import { openUrlInPreview } from "./openFileInPreview";
import { rendersServerTabNatively } from "./previewRuntime";
import { previewRuntimeTabId } from "./previewRuntimeTabId";
import {
  PREVIEW_MAX_LIVE_TABS,
  PREVIEW_SLEEP_CHECK_INTERVAL_MS,
  previewIdleTimeoutMs,
} from "./previewSleep";
import {
  type PreviewSleepFacts,
  runPreviewSleepPass,
  usePreviewSleepStore,
} from "./previewSleepStore";
import { serverPictureInPictureKey, useServerPictureInPictureKey } from "./serverPictureInPicture";

/** Every session this window renders as a hosted webview, in a fixed (non-display) order. */
function hostedBrowserSessions(
  previewByThreadKey: Record<string, ThreadPreviewState>,
  primaryEnvironmentId: EnvironmentId | null,
) {
  const activeSessions = Object.entries(previewByThreadKey).flatMap(([threadKey, previewState]) => {
    const threadRef = parseScopedThreadKey(threadKey);
    return threadRef
      ? Object.values(previewState.sessions)
          .filter(
            (snapshot) =>
              snapshot.runtime !== "server" ||
              rendersServerTabNatively(threadRef.environmentId, primaryEnvironmentId, snapshot),
          )
          .map((snapshot) => {
            const desktop = previewState.desktopByTabId[snapshot.tabId];
            return {
              threadRef,
              snapshot,
              runtimeTabId: previewRuntimeTabId(
                threadRef,
                previewState.serverEpoch,
                snapshot.tabId,
              ),
              pictureInPicture: desktop?.pictureInPicture ?? false,
              zoomFactor: desktop?.zoomFactor ?? 1,
              desktop: desktop ?? null,
            };
          })
      : [];
  });
  // Electron destroys a moved webview's guest, so the render order must not follow the server's
  // updatedAt order. Any fixed order works; this one is not a display order.
  return activeSessions.toSorted((left, right) =>
    left.runtimeTabId < right.runtimeTabId ? -1 : left.runtimeTabId > right.runtimeTabId ? 1 : 0,
  );
}

function startAnnotationThemeSync(preview: DesktopPreviewBridge): () => void {
  let lastSerializedTheme = "";
  const syncTheme = () => {
    const theme = readPreviewAnnotationTheme();
    const serializedTheme = JSON.stringify(theme);
    if (serializedTheme === lastSerializedTheme) return;
    lastSerializedTheme = serializedTheme;
    void preview.setAnnotationTheme(theme).catch(() => {
      lastSerializedTheme = "";
    });
  };
  // App services start before the first paint, when the theme styles may not be applied yet.
  const frameId = window.requestAnimationFrame(syncTheme);
  const observer = new MutationObserver(syncTheme);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["class", "style"],
  });
  const headObserver = new MutationObserver(syncTheme);
  headObserver.observe(document.head, {
    childList: true,
    subtree: true,
    characterData: true,
  });
  return () => {
    window.cancelAnimationFrame(frameId);
    observer.disconnect();
    headObserver.disconnect();
  };
}

function openLinkInPreview({ tabId, url, background }: DesktopPreviewOpenLinkEvent): void {
  const source = hostedBrowserSessions(
    readActivePreviewSessions(),
    appAtomRegistry.get(primaryEnvironmentIdAtom),
  ).find((session) => session.runtimeTabId === tabId);
  if (!source) return;
  void openUrlInPreview({
    threadRef: source.threadRef,
    url,
    openPreview: (input) => runAtomCommand(appAtomRegistry, previewEnvironment.open, input),
    profileId: source.snapshot.profileId,
    background,
  });
}

/** App-lifetime listeners for the desktop preview bridge: annotation theme, agent pointer, links. */
export function startElectronBrowserHost(): () => void {
  const preview = window.desktopBridge?.preview;
  if (!preview) return () => {};
  const disposers = [
    startAnnotationThemeSync(preview),
    preview.onPointerEvent((event) => {
      useBrowserPointerStore.getState().apply(event);
    }),
    preview.onOpenLink(openLinkInPreview),
    preview.onTunnelAccessRequest(({ requestId, environmentId }) => {
      void readPreviewTunnelUrl(environmentId).then((url) =>
        preview.resolveTunnelAccess(requestId, url),
      );
    }),
  ];
  return () => {
    for (const dispose of disposers) dispose();
  };
}

const threadKeyOf = (environmentId: string, threadId: string) =>
  `${environmentId}\u0000${threadId}`;

type HostedBrowserSession = ReturnType<typeof hostedBrowserSessions>[number];

/** The URL a woken tab reloads: the desktop's last committed page, else the server's. */
function resumeUrlOf(session: HostedBrowserSession): string | null {
  const desktopStatus = session.desktop?.navStatus;
  if (desktopStatus && desktopStatus._tag !== "Idle") return desktopStatus.url;
  return session.snapshot.navStatus._tag === "Idle" ? null : session.snapshot.navStatus.url;
}

/** Keeps idle and surplus guests asleep; see selectPreviewTabsToSleep for the rules. */
function usePreviewSleepController(sessions: ReadonlyArray<HostedBrowserSession>): void {
  const sleepAfterMinutes = useClientSettings((settings) => settings.browserSleepAfterMinutes);
  // Id lists rather than records, so layout and scroll updates do not rerender every webview.
  const visibleSurfaceIds = new Set(
    useBrowserSurfaceStore(
      useShallow((state) =>
        Object.entries(state.byTabId)
          .filter(([, surface]) => surface.visible && surface.rect !== null)
          .map(([id]) => id),
      ),
    ),
  );
  const activeSurfaceIds = new Set(
    useBrowserSurfaceStore(useShallow((state) => Object.keys(state.activityByTabId))),
  );
  const viewedIds = new Set(
    usePreviewSleepStore(useShallow((state) => Object.keys(state.viewers))),
  );
  const recordingTabIds = useActiveBrowserRecordingTabIds();
  const serverPictureInPicture = useServerPictureInPictureKey();
  const threadShells = useQuietThreadShells();
  const runningThreadKeys = new Set(
    threadShells
      .filter((shell) => threadRuntimeIsActive(shell.runtime))
      .map((shell) => threadKeyOf(shell.environmentId, shell.id)),
  );
  const facts: PreviewSleepFacts[] = sessions.map((session) => {
    const { runtimeTabId, desktop, snapshot, threadRef } = session;
    return {
      id: runtimeTabId,
      shown:
        visibleSurfaceIds.has(runtimeTabId) ||
        viewedIds.has(runtimeTabId) ||
        session.pictureInPicture ||
        serverPictureInPicture === serverPictureInPictureKey(threadRef.threadId, snapshot.tabId),
      pinned:
        (desktop?.audible ?? false) ||
        activeSurfaceIds.has(runtimeTabId) ||
        recordingTabIds.has(runtimeTabId) ||
        (desktop?.controller ?? "none") !== "none" ||
        (desktop?.loading ?? false),
      agentActive: runningThreadKeys.has(threadKeyOf(threadRef.environmentId, threadRef.threadId)),
    };
  });
  const factsKey = JSON.stringify(facts);
  const idleTimeoutMs = previewIdleTimeoutMs(sleepAfterMinutes);
  // Any pressure above normal sleeps every hidden tab at once, ignoring the idle timeout.
  const sleepAllHidden = useMemoryPressureLevel() !== "normal";
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- runs a sleep pass whenever a tab's facts change, then on a timer so idle tabs reach their timeout
  useEffect(() => {
    const tabs = JSON.parse(factsKey) as PreviewSleepFacts[];
    const pass = () =>
      runPreviewSleepPass(tabs, {
        now: Date.now(),
        idleTimeoutMs,
        maxLiveTabs: PREVIEW_MAX_LIVE_TABS,
        sleepAllHidden,
      });
    pass();
    const interval = window.setInterval(pass, PREVIEW_SLEEP_CHECK_INTERVAL_MS);
    return () => window.clearInterval(interval);
  }, [factsKey, idleTimeoutMs, sleepAllHidden]);
}

export function ElectronBrowserHost() {
  const previewByThreadKey = useActivePreviewSessions();
  const primaryEnvironmentId = useAtomValue(primaryEnvironmentIdAtom);
  useDesktopHostedPreviewSessions(primaryEnvironmentId);
  const sessions = hostedBrowserSessions(previewByThreadKey, primaryEnvironmentId);
  usePreviewSleepController(sessions);
  const sleeping = usePreviewSleepStore((state) => state.sleeping);

  if (!isElectron) return null;
  return (
    <div className="contents" data-electron-browser-host>
      {sessions.map((session) => {
        const { threadRef, snapshot, runtimeTabId, pictureInPicture, zoomFactor } = session;
        const url = snapshot.navStatus._tag === "Idle" ? null : snapshot.navStatus.url;
        return (
          <AuthorizedBrowserWebview
            key={runtimeTabId}
            threadRef={threadRef}
            tabId={snapshot.tabId}
            runtimeTabId={runtimeTabId}
            initialUrl={url}
            asleep={sleeping[runtimeTabId] === true}
            resumeUrl={resumeUrlOf(session)}
            viewport={snapshot.viewport ?? FILL_PREVIEW_VIEWPORT}
            pictureInPicture={pictureInPicture}
            profileId={snapshot.profileId}
            zoomFactor={zoomFactor}
            serverDriven={snapshot.runtime === "server"}
            {...(snapshot.runtime === "server"
              ? {
                  serverRendering: {
                    colorScheme: snapshot.colorScheme ?? "system",
                    zoomFactor: snapshot.zoomFactor ?? 1,
                  },
                }
              : {})}
          />
        );
      })}
    </div>
  );
}

function AuthorizedBrowserWebview(props: ComponentProps<typeof HostedBrowserWebview>) {
  const canOperatePreview = useEnvironmentScope(
    props.threadRef.environmentId,
    AuthPreviewOperateScope,
  );
  const profileId = useTabProfileId(props.profileId);
  return canOperatePreview ? <HostedBrowserWebview {...props} profileId={profileId} /> : null;
}

// Latch after hydration: Electron fixes the partition when the guest attaches.
function useTabProfileId(profileId: string | undefined): string | undefined {
  const hydrated = useClientSettingsHydrated();
  const defaultProfileId = useBrowserDefaults().profileId;
  const [fallback, setFallback] = useState<string | undefined>(undefined);
  if (profileId === undefined && hydrated && fallback === undefined) {
    setFallback(defaultProfileId);
  }
  return profileId ?? fallback;
}
