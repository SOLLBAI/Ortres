import { describe, expect, it, vi } from "vite-plus/test";

import { act, render } from "../../test/render";
import { HtmlBackground } from "./HtmlBackground";

const state = vi.hoisted(() => ({
  setting: null as {
    readonly kind?: "html" | "image";
    readonly html: string;
    readonly name: string;
    readonly enabled: boolean;
    readonly opacity: number;
    readonly updatedAt: string;
  } | null,
  loadState: { status: "ready" } as { status: "idle" | "loading" | "ready" | "error" },
  themes: [] as { id: string }[],
  toast: vi.fn<(input: unknown) => void>(),
}));

vi.mock("../hooks/useActiveScheme", () => ({
  useActiveSchemeId: () => "custom",
}));

vi.mock("../htmlBackgroundStore", () => ({
  loadHtmlBackgrounds: vi.fn(async () => state.loadState),
  useHtmlBackground: () => state.setting,
  useHtmlBackgroundLoadState: () => state.loadState,
}));

vi.mock("../themePalette", () => ({
  getCustomThemes: () => state.themes,
  subscribeToCustomThemes: () => () => {},
}));

vi.mock("gt-react", () => ({
  useGT: () => (message: string) => message,
}));

vi.mock("./ui/toast", () => ({
  toastManager: { add: state.toast },
}));

const background = {
  kind: "html" as const,
  html: "<h1>background</h1>",
  name: "background.html",
  enabled: true,
  opacity: 0.6,
  updatedAt: "2026-12-02T00:00:00.000Z",
};

function resetBackgroundState() {
  state.setting = background;
  state.loadState = { status: "ready" };
  state.themes = [{ id: "custom" }];
  state.toast.mockClear();
  delete document.documentElement.dataset.htmlBackground;
}

describe("HtmlBackground", () => {
  it("keeps the app opaque until the frame has painted", async () => {
    resetBackgroundState();
    await using _screen = await render(<HtmlBackground />);
    const frame = document.querySelector("iframe");
    expect(frame).not.toBeNull();
    expect(document.documentElement.dataset.htmlBackground).toBeUndefined();

    await act(async () => {
      frame!.dispatchEvent(new Event("load"));
    });

    await vi.waitFor(() => expect(document.documentElement.dataset.htmlBackground).toBe("true"));
  });

  it("falls back and explains when the store cannot be read", async () => {
    resetBackgroundState();
    state.loadState = { status: "error" };

    await using _screen = await render(<HtmlBackground />);

    expect(document.querySelector("iframe")).toBeNull();
    await vi.waitFor(() => expect(state.toast).toHaveBeenCalledTimes(1));
  });

  it("falls back and explains when an image cannot be decoded", async () => {
    resetBackgroundState();
    state.setting = { ...background, kind: "image", html: "data:image/png;base64,broken" };

    await using _screen = await render(<HtmlBackground />);

    await vi.waitFor(() => expect(state.toast).toHaveBeenCalledTimes(1));
    expect(document.querySelector("img")).toBeNull();
    expect(document.documentElement.dataset.htmlBackground).toBeUndefined();
  });
});
