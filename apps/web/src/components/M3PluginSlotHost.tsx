import { T, Var, useGT } from "gt-react";
import { useEffect, useRef, useState } from "react";

import { fetchPrimaryEnvironment } from "../environments/primary/environmentFetch";
import { useStableCallback } from "../hooks/useStableCallback";
import {
  setM3PluginsActiveCount,
  setM3PluginsManagerOpen,
  useM3PluginsState,
} from "./m3PluginsStore";
import { Dialog, DialogPopup, DialogTitle } from "./ui/dialog";
import { Sheet, SheetPopup, SheetTitle } from "./ui/sheet";
import { toastManager } from "./ui/toast";

const M3_PLUGIN_BRIDGE_VERSION = 1 as const;
const API_BASE = "/api/m3-plugins";

/** The server's `error` field, or a status-based fallback for a failed plugin action. */
async function responseError(response: Response, fallback: string): Promise<string> {
  try {
    const body = (await response.clone().json()) as { error?: unknown };
    if (typeof body.error === "string" && body.error.trim().length > 0) return body.error;
  } catch {
    // Not JSON; fall through to the status.
  }
  return `${fallback} (${response.status})`;
}

type M3PluginSlot = "sidebar-tab" | "right-panel" | "thread-toolbar" | "modal";

interface M3PluginManifest {
  readonly id: string;
  readonly name: string;
  readonly version: string;
  readonly description?: string;
  readonly runtime: { readonly type: "static" | "sidecar" };
  readonly slots: ReadonlyArray<M3PluginSlot>;
  readonly subscriptions: ReadonlyArray<string>;
}

interface M3PluginRecord {
  readonly manifest: M3PluginManifest;
  readonly enabled: boolean;
  readonly status: "active" | "disabled" | "starting" | "error";
  readonly entryUrl: string | null;
  readonly sidecarPort: number | null;
  readonly errorMessage?: string;
}

interface PluginListResponse {
  readonly pluginsDir: string;
  readonly plugins: ReadonlyArray<M3PluginRecord>;
}

interface BridgeCommandMessage {
  readonly version: typeof M3_PLUGIN_BRIDGE_VERSION;
  readonly type: "m3:command";
  readonly id: string;
  readonly pluginId: string;
  readonly command:
    | "plugin:ready"
    | "thread:create"
    | "prompt:inject"
    | "file:open"
    | "toast:show"
    | "plugins:list";
  readonly payload?: Record<string, unknown>;
}

const VALID_COMMANDS = new Set([
  "plugin:ready",
  "thread:create",
  "prompt:inject",
  "file:open",
  "toast:show",
  "plugins:list",
]);

function isBridgeCommand(value: unknown): value is BridgeCommandMessage {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const rec = value as Record<string, unknown>;
  return (
    rec.version === M3_PLUGIN_BRIDGE_VERSION &&
    rec.type === "m3:command" &&
    typeof rec.id === "string" &&
    typeof rec.pluginId === "string" &&
    typeof rec.command === "string" &&
    VALID_COMMANDS.has(rec.command)
  );
}

function buildBridgeEvent(eventName: string, payload: Record<string, unknown>) {
  return {
    version: M3_PLUGIN_BRIDGE_VERSION,
    type: "m3:event",
    event: eventName,
    payload,
    timestamp: new Date().toISOString(),
  };
}

/**
 * Single-line integration seam for `apps/web/src/routes/_chat.tsx`.
 * Renders sandboxed `<iframe>` slots (`sidebar-tab`, `right-panel`, `thread-toolbar`, `modal`),
 * manages the versioned `postMessage` Event Bridge, and provides a self-contained Plugin Manager.
 */
export function M3PluginSlotHost() {
  const gt = useGT();
  const [plugins, setPlugins] = useState<ReadonlyArray<M3PluginRecord>>([]);
  const [pluginsDir, setPluginsDir] = useState<string>("~/.m3/plugins");
  const managerOpen = useM3PluginsState().managerOpen;
  const [activeRightPluginId, setActiveRightPluginId] = useState<string | null>(null);
  const [activeTabPluginId, setActiveTabPluginId] = useState<string | null>(null);
  const [activeModalPluginId, setActiveModalPluginId] = useState<string | null>(null);
  const [installSource, setInstallSource] = useState("");
  const [installLink, setInstallLink] = useState(false);
  const [busy, setBusy] = useState(false);
  /** Set when the list request fails, so the empty state cannot claim no plugins are installed. */
  const [listError, setListError] = useState<string | null>(null);

  const iframeRefs = useRef<Map<string, HTMLIFrameElement>>(new Map());

  const fetchPlugins = async () => {
    try {
      const response = await fetchPrimaryEnvironment(API_BASE, { cache: "no-store" });
      if (!response.ok) {
        setListError(await responseError(response, gt("Action failed")));
        return;
      }
      const data = (await response.json()) as PluginListResponse;
      setListError(null);
      setPlugins(data.plugins ?? []);
      if (data.pluginsDir) setPluginsDir(data.pluginsDir);
    } catch (error) {
      setListError(error instanceof Error && error.message ? error.message : gt("Action failed"));
    }
  };
  const fetchPluginsStable = useStableCallback(fetchPlugins);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keeps the plugin list in step with the server on mount
  useEffect(() => {
    void fetchPluginsStable();
  }, [fetchPluginsStable]);

  // Opening the manager refreshes the list; installs, toggles and removals happen there.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- keeps the plugin list in step with the dialog opening
  useEffect(() => {
    if (managerOpen) void fetchPluginsStable();
  }, [managerOpen, fetchPluginsStable]);

  const broadcastEvent = (eventName: string, payload: Record<string, unknown>) => {
    const message = buildBridgeEvent(eventName, payload);
    for (const plugin of plugins) {
      if (!plugin.enabled) continue;
      if (
        plugin.manifest.subscriptions.length > 0 &&
        !plugin.manifest.subscriptions.includes(eventName) &&
        !plugin.manifest.subscriptions.includes("*")
      ) {
        continue;
      }
      const frame = iframeRefs.current.get(plugin.manifest.id);
      frame?.contentWindow?.postMessage(message, "*");
    }
  };

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- window postMessage listener for sandboxed plugin iframes
  useEffect(() => {
    const handleMessage = (event: MessageEvent) => {
      if (!isBridgeCommand(event.data)) return;
      const sourceIsRegistered = [...iframeRefs.current.values()].some(
        (frame) => frame.contentWindow === event.source,
      );
      if (!sourceIsRegistered) return;
      const msg = event.data;
      const reply = (
        outcome:
          | { readonly ok: true; readonly result?: unknown }
          | { readonly ok: false; readonly error: string },
      ) => {
        const target = event.source as Window | null;
        target?.postMessage(
          {
            version: M3_PLUGIN_BRIDGE_VERSION,
            type: "m3:response",
            id: msg.id,
            ...outcome,
          },
          "*",
        );
      };

      switch (msg.command) {
        case "plugin:ready":
          reply({
            ok: true,
            result: {
              url: window.location.href,
              pathname: window.location.pathname,
            },
          });
          break;
        case "plugins:list":
          reply({ ok: true, result: plugins });
          break;
        case "toast:show": {
          const title = typeof msg.payload?.title === "string" ? msg.payload.title : msg.pluginId;
          const description =
            typeof msg.payload?.description === "string" ? msg.payload.description : undefined;
          toastManager.add({
            type: "info",
            title,
            ...(description === undefined ? {} : { description }),
          });
          reply({ ok: true });
          break;
        }
        case "thread:create":
        case "prompt:inject":
        case "file:open":
          window.dispatchEvent(
            new CustomEvent(`m3-plugin:${msg.command}`, {
              detail: { pluginId: msg.pluginId, ...msg.payload },
            }),
          );
          reply({ ok: true, result: { dispatched: msg.command } });
          break;
      }
    };

    window.addEventListener("message", handleMessage);
    return () => window.removeEventListener("message", handleMessage);
  }, [plugins]);

  const activePlugins = plugins.filter((p) => p.enabled && p.entryUrl !== null);
  // The rail badge reads the count from the shared store, not this host's tree.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- publishing the plugin count to the shared store
  useEffect(() => {
    setM3PluginsActiveCount(activePlugins.length);
  }, [activePlugins.length]);
  const pluginsForSlot = (slot: M3PluginSlot) =>
    activePlugins.filter((p) => p.manifest.slots.includes(slot));

  const toolbarPlugins = pluginsForSlot("thread-toolbar");
  const rightPanelPlugins = pluginsForSlot("right-panel");
  const sidebarTabPlugins = pluginsForSlot("sidebar-tab");
  const modalPlugins = pluginsForSlot("modal");

  const activeRightPlugin = rightPanelPlugins.find((p) => p.manifest.id === activeRightPluginId);
  const activeTabPlugin = sidebarTabPlugins.find((p) => p.manifest.id === activeTabPluginId);
  const activeModalPlugin = modalPlugins.find((p) => p.manifest.id === activeModalPluginId);

  const registerIframe = (pluginId: string) => (el: HTMLIFrameElement | null) => {
    if (el) iframeRefs.current.set(pluginId, el);
    else iframeRefs.current.delete(pluginId);
  };

  const reportActionFailure = (title: string, message: string) => {
    toastManager.add({ type: "error", title, description: message });
  };

  const actionError = async (
    response: Response,
    json: { error?: unknown } | null,
    fallback: string,
  ): Promise<string> => {
    if (json !== null && typeof json.error === "string" && json.error.trim().length > 0) {
      return json.error;
    }
    return responseError(response, fallback);
  };

  const handleInstall = async () => {
    const source = installSource.trim();
    if (!source) return;
    setBusy(true);
    const request = async () => {
      try {
        const response = await fetchPrimaryEnvironment(`${API_BASE}/install`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ source, link: installLink }),
        });
        const json = (await response.json().catch(() => null)) as {
          ok?: boolean;
          error?: string;
        } | null;
        if (!response.ok || json?.ok !== true) {
          reportActionFailure(
            gt("Install failed"),
            await actionError(response, json, gt("Install failed")),
          );
          return;
        }
        setInstallSource("");
        await fetchPlugins();
        broadcastEvent("plugins:reloaded", { source });
      } catch (error) {
        reportActionFailure(
          gt("Install failed"),
          error instanceof Error && error.message ? error.message : gt("Install failed"),
        );
      }
    };
    await request().finally(() => setBusy(false));
  };

  const handleToggle = async (pluginId: string, enabled: boolean) => {
    setBusy(true);
    const request = async () => {
      try {
        const response = await fetchPrimaryEnvironment(`${API_BASE}/toggle`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ pluginId, enabled }),
        });
        const json = (await response.json().catch(() => null)) as {
          ok?: boolean;
          error?: string;
        } | null;
        if (!response.ok || json?.ok !== true) {
          reportActionFailure(
            gt("Action failed"),
            await actionError(response, json, gt("Action failed")),
          );
        }
        await fetchPlugins();
      } catch (error) {
        reportActionFailure(
          gt("Action failed"),
          error instanceof Error && error.message ? error.message : gt("Action failed"),
        );
      }
    };
    await request().finally(() => setBusy(false));
  };

  const handleUninstall = async (pluginId: string) => {
    setBusy(true);
    const request = async () => {
      try {
        const response = await fetchPrimaryEnvironment(`${API_BASE}/uninstall`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ pluginId }),
        });
        const json = (await response.json().catch(() => null)) as {
          ok?: boolean;
          error?: string;
        } | null;
        if (!response.ok || json?.ok !== true) {
          reportActionFailure(
            gt("Action failed"),
            await actionError(response, json, gt("Action failed")),
          );
          return;
        }
        if (activeRightPluginId === pluginId) setActiveRightPluginId(null);
        if (activeTabPluginId === pluginId) setActiveTabPluginId(null);
        if (activeModalPluginId === pluginId) setActiveModalPluginId(null);
        await fetchPlugins();
      } catch (error) {
        reportActionFailure(
          gt("Action failed"),
          error instanceof Error && error.message ? error.message : gt("Action failed"),
        );
      }
    };
    await request().finally(() => setBusy(false));
  };

  const handleReload = async () => {
    setBusy(true);
    const request = async () => {
      try {
        const response = await fetchPrimaryEnvironment(`${API_BASE}/reload`, { method: "POST" });
        const json = (await response.json().catch(() => null)) as {
          ok?: boolean;
          error?: string;
        } | null;
        if (!response.ok || json?.ok !== true) {
          reportActionFailure(
            gt("Action failed"),
            await actionError(response, json, gt("Action failed")),
          );
          return;
        }
        await fetchPlugins();
        toastManager.add({ type: "success", title: gt("Plugins reloaded") });
      } catch (error) {
        reportActionFailure(
          gt("Action failed"),
          error instanceof Error && error.message ? error.message : gt("Action failed"),
        );
      }
    };
    await request().finally(() => setBusy(false));
  };

  return (
    <>
      {toolbarPlugins.length > 0 ? (
        <div
          style={{
            position: "fixed",
            top: 8,
            right: 140,
            zIndex: 45,
            display: "flex",
            gap: 6,
            alignItems: "center",
          }}
        >
          {toolbarPlugins.map((plugin) => (
            <iframe
              key={plugin.manifest.id}
              ref={registerIframe(plugin.manifest.id)}
              title={plugin.manifest.name}
              src={plugin.entryUrl ?? undefined}
              sandbox="allow-scripts allow-forms"
              style={{
                height: 32,
                width: 180,
                border: "1px solid var(--border, #27272a)",
                borderRadius: 6,
                background: "transparent",
              }}
            />
          ))}
        </div>
      ) : null}

      {activeRightPlugin?.entryUrl ? (
        <Sheet
          open
          onOpenChange={(open) => {
            if (!open) setActiveRightPluginId(null);
          }}
        >
          <SheetPopup side="right" className="w-[420px] max-w-[90vw] overflow-hidden">
            <div className="flex items-center border-b px-3 py-2 pe-10">
              <SheetTitle>
                {activeRightPlugin.manifest.name} (v{activeRightPlugin.manifest.version})
              </SheetTitle>
            </div>
            <iframe
              ref={registerIframe(activeRightPlugin.manifest.id)}
              title={activeRightPlugin.manifest.name}
              src={activeRightPlugin.entryUrl}
              sandbox="allow-scripts allow-forms"
              className="min-h-0 w-full flex-1 border-0"
            />
          </SheetPopup>
        </Sheet>
      ) : null}

      {activeTabPlugin?.entryUrl ? (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setActiveTabPluginId(null);
          }}
        >
          <DialogPopup className="flex h-[calc(100dvh-3rem)] w-[calc(100vw-3rem)] max-w-none flex-col overflow-hidden">
            <div className="flex items-center border-b px-4 py-2.5 pe-10">
              <DialogTitle size="compact">{activeTabPlugin.manifest.name}</DialogTitle>
            </div>
            <iframe
              ref={registerIframe(activeTabPlugin.manifest.id)}
              title={activeTabPlugin.manifest.name}
              src={activeTabPlugin.entryUrl}
              sandbox="allow-scripts allow-forms"
              className="min-h-0 w-full flex-1 border-0"
            />
          </DialogPopup>
        </Dialog>
      ) : null}

      {activeModalPlugin?.entryUrl ? (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setActiveModalPluginId(null);
          }}
        >
          <DialogPopup className="flex h-[480px] max-h-[85vh] w-[640px] max-w-[92vw] flex-col overflow-hidden">
            <div className="flex items-center border-b px-4 py-2.5 pe-10">
              <DialogTitle size="compact">{activeModalPlugin.manifest.name}</DialogTitle>
            </div>
            <iframe
              ref={registerIframe(activeModalPlugin.manifest.id)}
              title={activeModalPlugin.manifest.name}
              src={activeModalPlugin.entryUrl}
              sandbox="allow-scripts allow-forms"
              className="min-h-0 w-full flex-1 border-0"
            />
          </DialogPopup>
        </Dialog>
      ) : null}
      <Dialog open={managerOpen} onOpenChange={setM3PluginsManagerOpen}>
        <DialogPopup className="max-h-[82vh] w-[640px] max-w-[92vw] overflow-auto sm:max-w-2xl">
          <div className="p-4 pe-10">
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
              <div>
                <DialogTitle size="compact">
                  <T>Ortres Plugins</T>
                </DialogTitle>
                <p style={{ fontSize: 11, opacity: 0.7, margin: "2px 0 0" }}>
                  <T>
                    User-space plugins loaded from{" "}
                    <code>
                      <Var>{pluginsDir}</Var>
                    </code>
                  </T>
                </p>
              </div>
              <div style={{ display: "flex", gap: 6 }}>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => void handleReload()}
                  style={{
                    fontSize: 12,
                    padding: "4px 10px",
                    borderRadius: 6,
                    border: "1px solid var(--border, #27272a)",
                    cursor: "pointer",
                  }}
                >
                  <T>Reload</T>
                </button>
              </div>
            </div>

            <div style={{ display: "flex", gap: 8, marginTop: 14, alignItems: "center" }}>
              <input
                value={installSource}
                onChange={(event) => setInstallSource(event.target.value)}
                placeholder={gt("Local path, git URL, or github:owner/repo")}
                disabled={busy}
                style={{
                  flex: 1,
                  fontSize: 12,
                  padding: "6px 10px",
                  borderRadius: 6,
                  border: "1px solid var(--border, #27272a)",
                  background: "transparent",
                }}
              />
              <label style={{ display: "flex", alignItems: "center", gap: 4, fontSize: 11 }}>
                <input
                  type="checkbox"
                  checked={installLink}
                  onChange={(event) => setInstallLink(event.target.checked)}
                />
                <T>Symlink</T>
              </label>
              <button
                type="button"
                disabled={busy || installSource.trim().length === 0}
                onClick={() => void handleInstall()}
                style={{
                  fontSize: 12,
                  padding: "6px 12px",
                  borderRadius: 6,
                  border: "1px solid var(--border, #27272a)",
                  cursor: "pointer",
                }}
              >
                <T>Install</T>
              </button>
            </div>

            <div style={{ marginTop: 14, display: "flex", flexDirection: "column", gap: 8 }}>
              {listError !== null ? (
                <div
                  role="alert"
                  style={{
                    display: "flex",
                    flexDirection: "column",
                    alignItems: "center",
                    gap: 8,
                    padding: "24px 0",
                    fontSize: 12,
                    textAlign: "center",
                  }}
                >
                  <p style={{ margin: 0, color: "#f87171" }}>{listError}</p>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void fetchPlugins()}
                    style={{
                      fontSize: 12,
                      padding: "4px 10px",
                      borderRadius: 6,
                      border: "1px solid var(--border, #27272a)",
                      cursor: "pointer",
                    }}
                  >
                    <T>Retry</T>
                  </button>
                </div>
              ) : plugins.length === 0 ? (
                <p style={{ fontSize: 12, opacity: 0.7, textAlign: "center", padding: "24px 0" }}>
                  <T>
                    Drop a folder with <code>plugin.json</code> into{" "}
                    <code>
                      <Var>{pluginsDir}</Var>
                    </code>{" "}
                    or install one above.
                  </T>
                </p>
              ) : (
                plugins.map((plugin) => (
                  <div
                    key={plugin.manifest.id}
                    style={{
                      padding: 10,
                      borderRadius: 8,
                      border: "1px solid var(--border, #27272a)",
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "center",
                      gap: 12,
                    }}
                  >
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontSize: 13, fontWeight: 600 }}>
                        {plugin.manifest.name}{" "}
                        <span style={{ fontSize: 11, opacity: 0.65 }}>
                          v{plugin.manifest.version} · {plugin.manifest.runtime.type}
                          {plugin.sidecarPort ? ` :${plugin.sidecarPort}` : ""}
                        </span>
                      </div>
                      {plugin.manifest.description ? (
                        <div style={{ fontSize: 11, opacity: 0.75, marginTop: 2 }}>
                          {plugin.manifest.description}
                        </div>
                      ) : null}
                      {plugin.errorMessage ? (
                        <div style={{ fontSize: 11, color: "#f87171", marginTop: 2 }}>
                          {plugin.errorMessage}
                        </div>
                      ) : null}
                      <div style={{ fontSize: 10, opacity: 0.6, marginTop: 3 }}>
                        <T>
                          Slots: <Var>{plugin.manifest.slots.join(", ")}</Var>
                        </T>
                        {plugin.manifest.subscriptions.length > 0 ? (
                          <>
                            {" · "}
                            <T>
                              Events: <Var>{plugin.manifest.subscriptions.join(", ")}</Var>
                            </T>
                          </>
                        ) : null}
                      </div>
                    </div>
                    <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
                      {plugin.enabled && plugin.manifest.slots.includes("right-panel") ? (
                        <button
                          type="button"
                          onClick={() => {
                            setActiveRightPluginId(plugin.manifest.id);
                            setM3PluginsManagerOpen(false);
                          }}
                          style={{
                            fontSize: 11,
                            padding: "4px 8px",
                            borderRadius: 6,
                            border: "1px solid var(--border, #27272a)",
                            cursor: "pointer",
                          }}
                        >
                          <T>Panel</T>
                        </button>
                      ) : null}
                      {plugin.enabled && plugin.manifest.slots.includes("sidebar-tab") ? (
                        <button
                          type="button"
                          onClick={() => {
                            setActiveTabPluginId(plugin.manifest.id);
                            setM3PluginsManagerOpen(false);
                          }}
                          style={{
                            fontSize: 11,
                            padding: "4px 8px",
                            borderRadius: 6,
                            border: "1px solid var(--border, #27272a)",
                            cursor: "pointer",
                          }}
                        >
                          <T>Tab</T>
                        </button>
                      ) : null}
                      {plugin.enabled && plugin.manifest.slots.includes("modal") ? (
                        <button
                          type="button"
                          onClick={() => {
                            setActiveModalPluginId(plugin.manifest.id);
                            setM3PluginsManagerOpen(false);
                          }}
                          style={{
                            fontSize: 11,
                            padding: "4px 8px",
                            borderRadius: 6,
                            border: "1px solid var(--border, #27272a)",
                            cursor: "pointer",
                          }}
                        >
                          <T>Modal</T>
                        </button>
                      ) : null}
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleToggle(plugin.manifest.id, !plugin.enabled)}
                        style={{
                          fontSize: 11,
                          padding: "4px 8px",
                          borderRadius: 6,
                          border: "1px solid var(--border, #27272a)",
                          cursor: "pointer",
                        }}
                      >
                        {plugin.enabled ? gt("Disable") : gt("Enable")}
                      </button>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleUninstall(plugin.manifest.id)}
                        style={{
                          fontSize: 11,
                          padding: "4px 8px",
                          borderRadius: 6,
                          border: "1px solid var(--border, #27272a)",
                          cursor: "pointer",
                        }}
                      >
                        <T>Remove</T>
                      </button>
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </DialogPopup>
      </Dialog>
    </>
  );
}
