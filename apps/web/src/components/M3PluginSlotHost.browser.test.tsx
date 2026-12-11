import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../test/render";
import { M3PluginSlotHost } from "./M3PluginSlotHost";
import { openM3PluginsManager, setM3PluginsManagerOpen } from "./m3PluginsStore";
import { toastManager } from "./ui/toast";

vi.mock("./ui/toast", () => ({ toastManager: { add: vi.fn() } }));

const pluginList = {
  pluginsDir: "~/.m3/plugins",
  plugins: [],
};

it("shows the server error when Reload fails instead of a success toast", async () => {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.endsWith("/reload")) {
      return Response.json({ ok: false, error: "reload exploded" }, { status: 500 });
    }
    if (init?.method === undefined || init.method === "GET") {
      return Response.json(pluginList);
    }
    return Response.json({ ok: true });
  });
  vi.stubGlobal("fetch", fetchMock);
  try {
    await using _screen = await render(<M3PluginSlotHost />);
    act(() => openM3PluginsManager());

    const dialog = page.getByRole("dialog", { name: "Ortres Plugins" });
    await expect.element(dialog).toBeVisible();
    const reload = page.getByRole("button", { name: "Reload" });
    reload.element().focus();
    await userEvent.keyboard("{Enter}");

    await vi.waitFor(() => {
      const errors = vi
        .mocked(toastManager.add)
        .mock.calls.map(([toast]) => toast)
        .filter((toast) => toast.type === "error");
      expect(errors).toHaveLength(1);
      expect(errors[0]?.description).toContain("reload exploded");
    });
    const successes = vi
      .mocked(toastManager.add)
      .mock.calls.map(([toast]) => toast)
      .filter((toast) => toast.type === "success");
    expect(successes).toHaveLength(0);
  } finally {
    setM3PluginsManagerOpen(false);
    vi.unstubAllGlobals();
    vi.mocked(toastManager.add).mockReset();
  }
});

it("closes the manager on Escape and names the close button", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => Response.json(pluginList)),
  );
  try {
    await using _screen = await render(<M3PluginSlotHost />);
    act(() => openM3PluginsManager());

    const dialog = page.getByRole("dialog", { name: "Ortres Plugins" });
    await expect.element(dialog).toBeVisible();
    await vi.waitFor(() => {
      expect(dialog.element().contains(document.activeElement)).toBe(true);
    });
    await expect.element(page.getByRole("button", { name: "Close" })).toBeVisible();

    await userEvent.keyboard("{Escape}");

    await expect
      .element(page.getByRole("dialog", { name: "Ortres Plugins" }))
      .not.toBeInTheDocument();
  } finally {
    setM3PluginsManagerOpen(false);
    vi.unstubAllGlobals();
    vi.mocked(toastManager.add).mockReset();
  }
});

const plugin = (id: string, name: string, slot: string) => ({
  manifest: {
    id,
    name,
    version: "1.0.0",
    runtime: { type: "static" },
    slots: [slot],
    subscriptions: [],
  },
  enabled: true,
  status: "active",
  entryUrl: `/api/m3-plugins/static/${id}/index.html?m3_plugin_id=${id}`,
  sidecarPort: null,
});

const bridgeMessage = (id: string) => ({
  version: 1,
  type: "m3:command",
  id,
  pluginId: "sandboxed",
  command: "file:open",
  payload: { path: "README.md" },
});

describe("M3 plugin iframes", () => {
  it("keeps plugins opaque and only accepts bridge messages from registered frames", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json({
          pluginsDir: "/home/user/.m3/plugins",
          plugins: [plugin("sandboxed", "Sandboxed plugin", "thread-toolbar")],
        }),
      ),
    );
    setM3PluginsManagerOpen(false);

    let onFileOpen: EventListener | null = null;
    let foreignFrame: HTMLIFrameElement | null = null;
    try {
      await using screen = await render(<M3PluginSlotHost />);
      const frameLocator = screen.getByTitle("Sandboxed plugin");
      await expect.element(frameLocator).toBeInTheDocument();
      await expect.element(frameLocator).toHaveAttribute("sandbox", "allow-scripts allow-forms");

      const registeredFrame = frameLocator.element() as HTMLIFrameElement;
      foreignFrame = document.createElement("iframe");
      document.body.append(foreignFrame);
      const onFileOpenMock = vi.fn();
      onFileOpen = (event) => {
        onFileOpenMock(event);
      };
      window.addEventListener("m3-plugin:file:open", onFileOpen);

      // `window` is not the contentWindow of a registered plugin frame.
      window.dispatchEvent(
        new MessageEvent("message", { data: bridgeMessage("window"), source: window }),
      );
      expect(onFileOpenMock).not.toHaveBeenCalled();

      window.dispatchEvent(
        new MessageEvent("message", {
          data: bridgeMessage("foreign"),
          source: foreignFrame.contentWindow,
        }),
      );
      expect(onFileOpenMock).not.toHaveBeenCalled();

      window.dispatchEvent(
        new MessageEvent("message", {
          data: bridgeMessage("registered"),
          source: registeredFrame.contentWindow,
        }),
      );
      expect(onFileOpenMock).toHaveBeenCalledTimes(1);
    } finally {
      if (onFileOpen !== null) window.removeEventListener("m3-plugin:file:open", onFileOpen);
      foreignFrame?.remove();
      vi.unstubAllGlobals();
    }
  });

  it("sandboxes every plugin iframe slot", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        Response.json({
          pluginsDir: "/home/user/.m3/plugins",
          plugins: [
            plugin("toolbar", "Toolbar plugin", "thread-toolbar"),
            plugin("panel", "Panel plugin", "right-panel"),
            plugin("tab", "Tab plugin", "sidebar-tab"),
            plugin("modal", "Modal plugin", "modal"),
          ],
        }),
      ),
    );
    setM3PluginsManagerOpen(false);

    try {
      await using screen = await render(<M3PluginSlotHost />);
      await expect
        .element(screen.getByTitle("Toolbar plugin"))
        .toHaveAttribute("sandbox", "allow-scripts allow-forms");

      const press = async (name: string) => {
        page.getByRole("button", { name }).element().focus();
        await userEvent.keyboard("{Enter}");
      };

      const openAndAssertSlot = async (button: string, title: string) => {
        act(() => openM3PluginsManager());
        const dialog = page.getByRole("dialog", { name: "Ortres Plugins" });
        await expect.element(dialog).toBeVisible();
        await press(button);

        await expect
          .element(page.getByTitle(title))
          .toHaveAttribute("sandbox", "allow-scripts allow-forms");

        await press("Close");
        await expect.element(dialog).not.toBeInTheDocument();
      };

      await openAndAssertSlot("Panel", "Panel plugin");
      await openAndAssertSlot("Tab", "Tab plugin");
      await openAndAssertSlot("Modal", "Modal plugin");
    } finally {
      setM3PluginsManagerOpen(false);
      vi.unstubAllGlobals();
      vi.mocked(toastManager.add).mockReset();
    }
  });
});
