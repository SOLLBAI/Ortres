import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { AppAtomRegistryProvider } from "../../rpc/atomRegistry";
import { render } from "../../../test/render";
import { UsagePage } from "./UsagePage";
import { readUsagePagePreferences, saveUsagePagePreferences } from "./usagePagePreferences";

describe("UsagePage period shortcuts in a browser", () => {
  it("changes the period from real keyboard events and shows the shortcut tooltips", async () => {
    vi.clearAllMocks();
    localStorage.clear();
    using _platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    saveUsagePagePreferences({ metric: "cost", windowDays: 30 });
    await using screen = await render(
      <AppAtomRegistryProvider>
        <UsagePage />
      </AppAtomRegistryProvider>,
      { router: "/usage" },
    );

    expect(screen.getByTitle("30 days (Ctrl+Shift+3)")).toBeTruthy();
    expect(screen.getByTitle("90 days (Ctrl+Shift+4)")).toBeTruthy();

    await userEvent.keyboard("{Control>}{Shift>}1{/Shift}{/Control}");
    expect(readUsagePagePreferences()?.windowDays).toBe(1);

    await userEvent.keyboard("{Control>}{Shift>}3{/Shift}{/Control}");
    expect(readUsagePagePreferences()?.windowDays).toBe(30);

    await userEvent.keyboard("{Control>}{Shift>}4{/Shift}{/Control}");
    expect(readUsagePagePreferences()?.windowDays).toBe(90);

    await userEvent.keyboard("{Control>}{Shift>}2{/Shift}{/Control}");
    expect(readUsagePagePreferences()?.windowDays).toBe(7);
  });

  it("uses Option shortcuts on macOS and ignores screenshot chords", async () => {
    vi.clearAllMocks();
    localStorage.clear();
    using _platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
    saveUsagePagePreferences({ metric: "cost", windowDays: 30 });
    await using screen = await render(
      <AppAtomRegistryProvider>
        <UsagePage />
      </AppAtomRegistryProvider>,
      { router: "/usage" },
    );

    expect(screen.getByTitle("30 days (⌥⌘3)")).toBeTruthy();
    expect(screen.getByTitle("90 days (⌥⌘4)")).toBeTruthy();

    await userEvent.keyboard("{Meta>}{Shift>}1{/Shift}{/Meta}");
    expect(readUsagePagePreferences()?.windowDays).toBe(1);

    await userEvent.keyboard("{Meta>}{Shift>}3{/Shift}{/Meta}");
    expect(readUsagePagePreferences()?.windowDays).toBe(1);

    await userEvent.keyboard("{Meta>}{Alt>}3{/Alt}{/Meta}");
    expect(readUsagePagePreferences()?.windowDays).toBe(30);

    await userEvent.keyboard("{Meta>}{Alt>}4{/Alt}{/Meta}");
    expect(readUsagePagePreferences()?.windowDays).toBe(90);
  });
});
