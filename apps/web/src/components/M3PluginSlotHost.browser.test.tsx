import { expect, it, vi } from "vite-plus/test";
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
