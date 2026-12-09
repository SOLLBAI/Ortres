import type { PanelAnimationDurationMs } from "@t3tools/contracts/settings";
import { describe, expect, it, vi } from "vite-plus/test";

import { act, fakeTimers, render } from "../test/render";
import { usePanelPresence } from "./panelAnimations";

const TWO_MINUTES_MS = 2 * 60_000;
const DURATION_MS = 200 as PanelAnimationDurationMs;

// The right panel renders its surface (terminal, diff, preview) only while present, as ChatView
// does with `rightPanelPresence.present`.
function RightPanel(props: { readonly open: boolean; readonly animated: boolean }) {
  const presence = usePanelPresence(
    props.open,
    { surface: "terminal" },
    props.animated,
    "thread-a",
    DURATION_MS,
  );
  return presence.present ? <div data-testid="surface">{presence.value?.surface}</div> : null;
}

const surfaceCount = (container: HTMLElement) =>
  container.querySelectorAll('[data-testid="surface"]').length;

describe("right panel presence", () => {
  it("unmounts the surface as soon as the panel closes without animation", async () => {
    using _timers = fakeTimers();
    await using screen = await render(<RightPanel open animated={false} />, { router: false });
    expect(surfaceCount(screen.container)).toBe(1);

    await screen.rerender(<RightPanel open={false} animated={false} />);
    expect(surfaceCount(screen.container)).toBe(0);
  });

  it("keeps the surface only for the exit animation, never for two minutes", async () => {
    using _timers = fakeTimers();
    await using screen = await render(<RightPanel open animated />, { router: false });

    await screen.rerender(<RightPanel open={false} animated />);
    expect(surfaceCount(screen.container)).toBe(1);

    await act(() => vi.advanceTimersByTime(DURATION_MS));
    expect(surfaceCount(screen.container)).toBe(0);

    await act(() => vi.advanceTimersByTime(TWO_MINUTES_MS));
    expect(surfaceCount(screen.container)).toBe(0);
  });

  it("mounts the surface again on reopen", async () => {
    using _timers = fakeTimers();
    await using screen = await render(<RightPanel open animated={false} />, { router: false });
    await screen.rerender(<RightPanel open={false} animated={false} />);
    await act(() => vi.advanceTimersByTime(TWO_MINUTES_MS));

    await screen.rerender(<RightPanel open animated={false} />);
    expect(surfaceCount(screen.container)).toBe(1);
  });
});
