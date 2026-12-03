import { msg } from "gt-react";
import { m } from "../i18n/messages";
import {
  type EnvironmentThreadShell,
  type PendingSubagentRequest,
  presentThreadShell,
} from "@t3tools/client-runtime/state/models";
import { isShownUnderParent } from "@t3tools/client-runtime/state/threads";
import type { AnyRouter } from "@tanstack/react-router";
import { parseThreadKey, threadKey } from "@t3tools/client-runtime/state/entities";
import type { EnvironmentId, OrchestrationV2ThreadShell, ThreadId } from "@t3tools/contracts";
import { monitorHoldsWakeCompletion } from "@t3tools/shared/orchestrationV2PendingBackgroundWork";
import type { ClientSettings } from "@t3tools/contracts/settings";
import * as Option from "effect/Option";
import type { AtomRegistry } from "effect/reactivity";
import type { ReactNode } from "react";
import {
  CircleAlertIcon,
  CircleCheckIcon,
  MessageCircleQuestionIcon,
  ShieldQuestionIcon,
} from "lucide-react";

import { getClientSettings, subscribeClientSettings } from "../hooks/useSettings";
import { isWindowsPlatform } from "../lib/utils";
import { environmentSummaries } from "../state/presentation";
import { environmentShell } from "../state/shell";
import { environmentThreadShells } from "../state/threads";
import {
  hasDesktopNotifications,
  hasNotificationSound,
  notificationTag,
  playNotificationSound,
  setNotificationBadge,
  threadNotificationTag,
  unlockNotificationAudio,
} from "../threadNotifications";
import {
  createWorkspaceCompletionGate,
  subscribeWorkspaceCompletions,
  type WorkspaceCompletionEvent,
} from "./agentsWorkspace/workspaceCompletionNotifications";
import { resolveBackgroundThreadRequest } from "./backgroundThreadAnnouncement";
import { resolveSidebarThreadStatus, type SidebarThreadStatus } from "./Sidebar.logic";
import {
  createThreadNotificationGate,
  isSnoozedForNotification,
  type ThreadNotificationKind,
  type ThreadNotificationObservation,
} from "./ThreadNotificationCoordinator.logic";
import { toastManager } from "./ui/toast";

interface NotificationState extends ThreadNotificationObservation {
  readonly raw: OrchestrationV2ThreadShell;
  readonly subagentRequest: PendingSubagentRequest | null;
  readonly thread: EnvironmentThreadShell;
  readonly status: SidebarThreadStatus;
}

type ToastId = ReturnType<typeof toastManager.add>;

const WORKSPACE_TOAST_PREFIX = "workspace:";

interface WatchedEnvironment {
  unsubscribe: () => void;
  previous: Map<ThreadId, NotificationState>;
  reconnecting: boolean;
  readonly gate: ReturnType<typeof createThreadNotificationGate<ThreadId>>;
}

interface AlertPresentation {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId | null;
  readonly title: string;
  readonly body: string;
  readonly tag: string;
  readonly toastKey: string;
  readonly active: boolean;
  readonly sound: ThreadNotificationKind;
  readonly toastType: "success" | "warning" | "error";
  readonly icon: ReactNode;
  readonly actionLabel: string;
  readonly onOpen: () => void;
  readonly requireInteraction: boolean;
}

type WorkspaceChatTarget =
  | { readonly kind: "thread"; readonly environmentId: EnvironmentId; readonly threadId: ThreadId }
  | { readonly kind: "agent"; readonly agentId: string }
  | { readonly kind: "team"; readonly teamId: string };

function workspaceChatTarget(event: WorkspaceCompletionEvent): WorkspaceChatTarget | null {
  if (event.threadId !== null) {
    return { kind: "thread", environmentId: event.environmentId, threadId: event.threadId };
  }
  if (event.kind === "team") {
    return event.teamId === null ? null : { kind: "team", teamId: event.teamId };
  }
  if (event.teamId !== null) return { kind: "team", teamId: event.teamId };
  return event.agentId === null ? null : { kind: "agent", agentId: event.agentId };
}

/**
 * Turns thread status transitions in every connected environment into sounds, in-app toasts,
 * and desktop notifications, and keeps the dock badge in step with the unread ones.
 */
export function startThreadNotifications(
  registry: AtomRegistry.AtomRegistry,
  router: AnyRouter,
): () => void {
  const pending = new Map<
    string,
    { environmentId: EnvironmentId; threadId: ThreadId | null; notification: Notification }
  >();
  const watched = new Map<EnvironmentId, WatchedEnvironment>();

  const trackNotification = (entry: {
    environmentId: EnvironmentId;
    threadId: ThreadId | null;
    notification: Notification;
  }) => {
    pending.get(entry.notification.tag)?.notification.close();
    pending.set(entry.notification.tag, entry);
    setNotificationBadge(pending.size);
  };
  // Toast ids by surface key, so hiding or opening a surface, or removing its environment, closes them.
  const openToasts = new Map<string, Array<ToastId>>();
  const forgetToast = (key: string, toastId: ToastId) => {
    const remaining = (openToasts.get(key) ?? []).filter((id) => id !== toastId);
    if (remaining.length === 0) openToasts.delete(key);
    else openToasts.set(key, remaining);
  };
  const closeToasts = (shouldClose: (key: string) => boolean) => {
    for (const [key, toastIds] of openToasts) {
      if (!shouldClose(key)) continue;
      for (const toastId of toastIds) toastManager.close(toastId);
      openToasts.delete(key);
    }
  };
  const activeThread = () =>
    (router.state.matches.at(-1)?.params ?? {}) as {
      environmentId?: EnvironmentId;
      threadId?: ThreadId;
    };
  const environmentOfToastKey = (key: string): EnvironmentId =>
    (key.startsWith(WORKSPACE_TOAST_PREFIX)
      ? key.slice(WORKSPACE_TOAST_PREFIX.length).split(":")[0]
      : parseThreadKey(key).environmentId) as EnvironmentId;
  const closeOpenedThreadToasts = () => {
    const { environmentId, threadId } = activeThread();
    if (environmentId === undefined || threadId === undefined) return;
    const opened = threadKey({ environmentId, threadId });
    closeToasts((key) => key === opened);
  };
  // A notification shown before the tag filter turned on must not stay on screen. While hiding,
  // one whose thread left the live list (archived) cannot be judged, so it closes too.
  const closeHiddenPending = () => {
    const hidden = registry.get(environmentThreadShells.hiddenThreadKeysAtom);
    const live = registry.get(environmentThreadShells.anyEnvironmentHidingAtom)
      ? new Set(registry.get(environmentThreadShells.threadRefsAtom).map(threadKey))
      : null;
    const shouldClose = (key: string) =>
      !key.startsWith(WORKSPACE_TOAST_PREFIX) &&
      (hidden.has(key) || (live !== null && !live.has(key)));
    closeToasts(shouldClose);
    const count = pending.size;
    for (const [tag, entry] of pending) {
      const threadId = entry.threadId;
      if (threadId === null) continue;
      if (!shouldClose(threadKey({ environmentId: entry.environmentId, threadId }))) continue;
      entry.notification.close();
      pending.delete(tag);
    }
    if (count !== pending.size) setNotificationBadge(pending.size);
  };
  const clearPending = () => {
    for (const { notification } of pending.values()) notification.close();
    pending.clear();
    setNotificationBadge(0);
  };

  const presentAlert = (alert: AlertPresentation) => {
    const { notificationMode: mode, inAppNotificationsEnabled } = getClientSettings();
    if (hasNotificationSound(mode)) {
      void playNotificationSound(alert.sound, () =>
        hasNotificationSound(getClientSettings().notificationMode),
      );
    }
    if (
      inAppNotificationsEnabled &&
      document.visibilityState === "visible" &&
      document.hasFocus() &&
      !alert.active
    ) {
      const toastId: ToastId = toastManager.add({
        onRemove: (): void => forgetToast(alert.toastKey, toastId),
        type: alert.toastType,
        title: alert.title,
        description: alert.body,
        data: { hideCopyButton: true, leadingIcon: alert.icon },
        actionProps: {
          children: alert.actionLabel,
          onClick: () => {
            toastManager.close(toastId);
            alert.onOpen();
          },
        },
      });
      openToasts.set(alert.toastKey, [...(openToasts.get(alert.toastKey) ?? []), toastId]);
      return;
    }
    if (
      !hasDesktopNotifications(mode) ||
      (document.visibilityState === "visible" && document.hasFocus()) ||
      typeof Notification === "undefined" ||
      Notification.permission !== "granted"
    )
      return;
    try {
      const notification = new Notification(alert.title, {
        body: alert.body,
        tag: alert.tag,
        silent: true,
        requireInteraction: alert.requireInteraction,
      });
      trackNotification({
        environmentId: alert.environmentId,
        threadId: alert.threadId,
        notification,
      });
      notification.addEventListener("click", () => {
        notification.close();
        window.focus();
        void window.desktopBridge?.revealWindow().catch(() => undefined);
        alert.onOpen();
      });
    } catch {
      // Some browsers expose Notification but reject desktop presentation.
    }
  };

  const present = (
    environmentId: EnvironmentId,
    state: NotificationState,
    kind: ThreadNotificationKind,
  ) => {
    const { thread, status } = state;
    if (
      registry
        .get(environmentThreadShells.hiddenThreadKeysAtom)
        .has(threadKey({ environmentId, threadId: thread.id }))
    )
      return;
    const active = activeThread();
    presentAlert({
      environmentId,
      threadId: thread.id,
      title:
        kind === "completion"
          ? m(msg("Thread completed"))
          : status === "approval"
            ? m(msg("Approval needed"))
            : status === "limited"
              ? m(msg("Usage limit reached"))
              : status === "failed"
                ? m(msg("Thread failed"))
                : status === "request"
                  ? m(msg("Guest request"))
                  : m(msg("Input needed")),
      body: thread.title,
      tag: threadNotificationTag(environmentId, thread.id),
      toastKey: threadKey({ environmentId, threadId: thread.id }),
      active: active.environmentId === environmentId && active.threadId === thread.id,
      sound: kind,
      toastType: kind === "completion" ? "success" : status === "failed" ? "error" : "warning",
      icon:
        kind === "completion" ? (
          <CircleCheckIcon aria-hidden className="size-4 text-success-foreground" />
        ) : status === "approval" ? (
          <ShieldQuestionIcon aria-hidden className="size-4 text-warning-foreground" />
        ) : status === "limited" ? (
          <CircleAlertIcon aria-hidden className="size-4 text-warning-foreground" />
        ) : status === "failed" ? (
          <CircleAlertIcon aria-hidden className="size-4 text-destructive-foreground" />
        ) : (
          <MessageCircleQuestionIcon aria-hidden className="size-4 text-info-foreground" />
        ),
      actionLabel: m(msg("Open thread")),
      onOpen: () => {
        void router.navigate({
          to: "/$environmentId/$threadId",
          params: { environmentId, threadId: thread.id },
        });
      },
      requireInteraction: kind === "completion" && isWindowsPlatform(navigator.platform),
    });
  };

  const activeWorkspaceChat = (target: WorkspaceChatTarget): boolean => {
    if (target.kind === "thread") {
      const active = activeThread();
      return active.environmentId === target.environmentId && active.threadId === target.threadId;
    }
    const location = router.state.location;
    if (location.pathname !== "/agents") return false;
    const search = (location.search ?? {}) as {
      readonly agent?: unknown;
      readonly team?: unknown;
    };
    return target.kind === "agent"
      ? search.agent === target.agentId
      : search.team === target.teamId;
  };

  const openWorkspaceChat = (target: WorkspaceChatTarget) => {
    if (target.kind === "thread") {
      void router.navigate({
        to: "/$environmentId/$threadId",
        params: { environmentId: target.environmentId, threadId: target.threadId },
      });
      return;
    }
    void router.navigate({
      to: "/agents",
      search: target.kind === "agent" ? { agent: target.agentId } : { team: target.teamId },
    });
  };

  const presentWorkspaceCompletion = (event: WorkspaceCompletionEvent) => {
    const target = workspaceChatTarget(event);
    presentAlert({
      environmentId: event.environmentId,
      threadId: null,
      title: event.kind === "agent" ? m(msg("Agent completed")) : m(msg("Team completed")),
      body: event.name,
      tag: notificationTag(event.environmentId, `${event.kind}:${event.id}`),
      toastKey: `${WORKSPACE_TOAST_PREFIX}${event.environmentId}:${event.kind}:${event.id}`,
      active: target !== null && activeWorkspaceChat(target),
      sound: "completion",
      toastType: "success",
      icon: <CircleCheckIcon aria-hidden className="size-4 text-success-foreground" />,
      actionLabel:
        target?.kind === "thread"
          ? m(msg("Open thread"))
          : target?.kind === "team"
            ? m(msg("Open team"))
            : m(msg("Open agent")),
      onOpen: () => {
        if (target !== null) openWorkspaceChat(target);
      },
      requireInteraction: isWindowsPlatform(navigator.platform),
    });
  };

  const observeThreads = (
    environmentId: EnvironmentId,
    entry: WatchedEnvironment,
    threads: ReadonlyArray<OrchestrationV2ThreadShell>,
  ) => {
    const previous = entry.previous;
    const next = new Map<ThreadId, NotificationState>();
    // A parent here also hears of what its tasks on linked environments ask.
    const subagentRequests = registry.get(
      environmentThreadShells.pendingSubagentRequestsAtom(environmentId),
    );
    const delegatedUnderParent = registry.get(environmentThreadShells.delegatedUnderParentAtom);
    const changed: Array<[NotificationState | undefined, NotificationState]> = [];
    for (const rawThread of threads) {
      if (
        isShownUnderParent(
          { environmentId, threadId: rawThread.id },
          rawThread.lineage,
          delegatedUnderParent,
        )
      ) {
        continue;
      }
      const prior = previous.get(rawThread.id);
      const subagentRequest = subagentRequests.get(rawThread.id) ?? null;
      if (
        !entry.reconnecting &&
        prior?.raw === rawThread &&
        prior.subagentRequest === subagentRequest
      ) {
        next.set(rawThread.id, prior);
        continue;
      }
      const thread = presentThreadShell(environmentId, rawThread, subagentRequest);
      let status = resolveSidebarThreadStatus(thread);
      if (status === "ready" && thread.latestRun?.status === "failed") status = "failed";
      const needsAttention =
        status === "input" ||
        status === "request" ||
        status === "approval" ||
        status === "failed" ||
        status === "limited";
      const requestId = needsAttention ? resolveBackgroundThreadRequest(thread).requestId : null;
      // Queued messages become the latest run while a request stays pending, so a request
      // with an id is keyed by that id alone and announces once.
      const attention = !needsAttention
        ? null
        : requestId !== null
          ? `${status}:${requestId}`
          : `${thread.latestRun?.runId ?? ""}:${status}`;
      const completed = status === "ready" && thread.latestRun?.status === "completed";
      const settled = completed && !monitorHoldsWakeCompletion(rawThread);
      const parsedCompletedAt = Date.parse(thread.latestRun?.completedAt ?? "");
      const completedAt = Number.isFinite(parsedCompletedAt) ? parsedCompletedAt : null;
      const state = {
        raw: rawThread,
        subagentRequest,
        thread,
        status,
        attention,
        requestId,
        settled,
        completedAt: settled ? completedAt : null,
        backgroundWake: rawThread.latestRunBackgroundWake === true,
      };
      next.set(thread.id, state);
      changed.push([prior, state]);
    }
    entry.reconnecting = false;
    entry.previous = next;
    entry.gate.retain(new Set(next.keys()));
    const now = Date.now();
    for (const [prior, state] of changed) {
      entry.gate.observe(state.thread.id, prior, state, {
        archived: state.thread.archivedAt !== null,
        quiet: state.raw.latestRunStopRequested === true,
        snoozed: isSnoozedForNotification(state.thread, state.completedAt, now),
      });
    }
  };

  const watchEnvironment = (environmentId: EnvironmentId): WatchedEnvironment => {
    const entry: WatchedEnvironment = {
      previous: new Map(),
      reconnecting: false,
      unsubscribe: () => {},
      gate: createThreadNotificationGate<ThreadId>((threadId, kind) => {
        const state = entry.previous.get(threadId);
        if (state) present(environmentId, state, kind);
      }),
    };
    let threads: ReadonlyArray<OrchestrationV2ThreadShell> | null = null;
    const unsubscribeShell = registry.subscribe(
      environmentShell.stateValueAtom(environmentId),
      (shell) => {
        threads =
          shell.status === "live" && Option.isSome(shell.snapshot)
            ? shell.snapshot.value.threads
            : null;
        if (threads !== null) {
          observeThreads(environmentId, entry, threads);
          return;
        }
        entry.reconnecting = true;
        entry.gate.pause();
      },
      { immediate: true },
    );
    const reobserve = () => {
      if (threads !== null) observeThreads(environmentId, entry, threads);
    };
    const unsubscribeRequests = registry.subscribe(
      environmentThreadShells.pendingSubagentRequestsAtom(environmentId),
      reobserve,
    );
    const unsubscribeDelegated = registry.subscribe(
      environmentThreadShells.delegatedUnderParentAtom,
      reobserve,
    );
    entry.unsubscribe = () => {
      unsubscribeShell();
      unsubscribeRequests();
      unsubscribeDelegated();
      entry.gate.clear();
    };
    return entry;
  };

  const syncEnvironments = () => {
    const { notificationMode, inAppNotificationsEnabled } = getClientSettings();
    const enabled = notificationMode !== "off" || inAppNotificationsEnabled;
    if (!enabled) closeToasts(() => true);
    const environmentIds = enabled ? registry.get(environmentSummaries.environmentIdsAtom) : [];
    const activeIds = new Set(environmentIds);
    for (const [environmentId, entry] of watched) {
      if (activeIds.has(environmentId)) continue;
      entry.unsubscribe();
      watched.delete(environmentId);
    }
    for (const environmentId of environmentIds) {
      if (!watched.has(environmentId)) watched.set(environmentId, watchEnvironment(environmentId));
    }
  };

  const pruneRemovedEnvironments = () => {
    const activeIds = new Set(registry.get(environmentSummaries.environmentIdsAtom));
    closeToasts((key) => !activeIds.has(environmentOfToastKey(key)));
    const count = pending.size;
    for (const [tag, entry] of pending) {
      if (activeIds.has(entry.environmentId)) continue;
      entry.notification.close();
      pending.delete(tag);
    }
    if (count !== pending.size) setNotificationBadge(pending.size);
  };

  // Listeners that only exist for some notification modes, rebuilt when the mode changes.
  let appliedMode: ClientSettings["notificationMode"] | null = null;
  let stopModeListeners = () => {};
  const applyMode = () => {
    const nextMode = getClientSettings().notificationMode;
    if (nextMode === appliedMode) return;
    appliedMode = nextMode;
    stopModeListeners();
    clearPending();
    const stops: Array<() => void> = [];
    if (hasDesktopNotifications(nextMode)) {
      const unsubscribeBadgeClear = window.desktopBridge?.onNotificationBadgeClear(clearPending);
      window.addEventListener("focus", clearPending);
      stops.push(() => {
        unsubscribeBadgeClear?.();
        window.removeEventListener("focus", clearPending);
        clearPending();
      });
    }
    if (hasNotificationSound(nextMode)) {
      // Electron's default autoplay policy needs no gesture, unlike browsers.
      if (window.desktopBridge) unlockNotificationAudio();
      document.addEventListener("pointerdown", unlockNotificationAudio);
      document.addEventListener("keydown", unlockNotificationAudio);
      stops.push(() => {
        document.removeEventListener("pointerdown", unlockNotificationAudio);
        document.removeEventListener("keydown", unlockNotificationAudio);
      });
    }
    stopModeListeners = () => {
      for (const stop of stops) stop();
    };
  };

  const onSettings = () => {
    applyMode();
    syncEnvironments();
  };
  const unsubscribeSettings = subscribeClientSettings(onSettings);
  const workspaceCompletionGate = createWorkspaceCompletionGate();
  const unsubscribeWorkspaceCompletions = subscribeWorkspaceCompletions((event) => {
    if (!workspaceCompletionGate.accept(event, Date.now())) return;
    presentWorkspaceCompletion(event);
  });
  const unsubscribeEnvironmentIds = registry.subscribe(
    environmentSummaries.environmentIdsAtom,
    () => {
      pruneRemovedEnvironments();
      syncEnvironments();
    },
  );
  const unsubscribeHidden = [
    registry.subscribe(environmentThreadShells.hiddenThreadKeysAtom, closeHiddenPending),
    registry.subscribe(environmentThreadShells.anyEnvironmentHidingAtom, closeHiddenPending),
    registry.subscribe(environmentThreadShells.threadRefsAtom, closeHiddenPending),
  ];
  const unsubscribeRoute = router.subscribe("onResolved", closeOpenedThreadToasts);
  onSettings();

  return () => {
    unsubscribeSettings();
    unsubscribeWorkspaceCompletions();
    unsubscribeEnvironmentIds();
    for (const unsubscribe of unsubscribeHidden) unsubscribe();
    unsubscribeRoute();
    for (const entry of watched.values()) entry.unsubscribe();
    watched.clear();
    stopModeListeners();
    closeToasts(() => true);
  };
}
