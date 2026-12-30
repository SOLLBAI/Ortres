import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";

import { render } from "../../test/render";
import { AppRail } from "./AppRail";
import { M3PluginSlotHost } from "./M3PluginSlotHost";
import { TooltipProvider } from "./ui/tooltip";

vi.mock("../state/environments", () => ({
  useIssuesSupported: () => false,
  usePullRequestsSupported: () => false,
}));
vi.mock("../state/entities", () => ({ useVisibleThreadShells: () => [] }));
// The rail's account menu owns its own environment queries; this test is about plugins.
vi.mock("./AppRailAccountButton", () => ({ AppRailAccountButton: () => null }));

describe("Plugins in the app rail", () => {
  it("opens the plugin manager from the rail and renders no floating pill", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        json: async () => ({ plugins: [], pluginsDir: "~/.m3/plugins" }),
      })),
    );
    await page.viewport(1280, 800);
    await using screen = await render(
      <TooltipProvider>
        <AppRail />
        <M3PluginSlotHost />
      </TooltipProvider>,
    );

    const nav = screen.getByRole("navigation", { name: "Primary navigation" });
    const plugins = nav.getByRole("button", { name: "Plugins" });
    await expect.element(plugins).toBeInTheDocument();
    // The old floating pill carried its own label; nothing fixed remains outside the rail.
    expect(screen.container.querySelector('button[aria-label="Ortres Plugins"]')).toBeNull();

    await userEvent.click(plugins.element());
    await expect.element(page.getByRole("dialog", { name: "Ortres Plugins" })).toBeInTheDocument();
    vi.unstubAllGlobals();
  });

  it("ignores bridge commands sent by a frame that is not a registered plugin", async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      json: async () => ({ plugins: [], pluginsDir: "~/.m3/plugins" }),
    }));
    vi.stubGlobal("fetch", fetchMock);
    await using screen = await render(<M3PluginSlotHost />);
    // The mount effect fetched the plugin list, so the bridge listener is installed.
    expect(fetchMock).toHaveBeenCalled();
    expect(screen.container.isConnected).toBe(true);

    let forwarded = 0;
    const onThreadCreate = () => {
      forwarded += 1;
    };
    window.addEventListener("m3-plugin:thread:create", onThreadCreate);
    try {
      // `window` is a foreign source: no plugin iframe owns it.
      window.dispatchEvent(
        new MessageEvent("message", {
          source: window,
          data: {
            version: 1,
            type: "m3:command",
            id: "cmd_foreign",
            pluginId: "intruder",
            command: "thread:create",
            payload: { title: "hijacked" },
          },
        }),
      );
      expect(forwarded).toBe(0);
    } finally {
      window.removeEventListener("m3-plugin:thread:create", onThreadCreate);
      vi.unstubAllGlobals();
    }
  });
});
