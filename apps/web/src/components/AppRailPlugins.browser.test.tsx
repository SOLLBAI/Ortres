import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";

import { render } from "../../test/render";
import { AppRail } from "./AppRail";
import { M3PluginSlotHost } from "./M3PluginSlotHost";
import { TooltipProvider } from "./ui/tooltip";

vi.mock("../state/environments", () => ({ usePullRequestsSupported: () => false }));
vi.mock("../state/entities", () => ({ useVisibleThreadShells: () => [] }));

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
});
