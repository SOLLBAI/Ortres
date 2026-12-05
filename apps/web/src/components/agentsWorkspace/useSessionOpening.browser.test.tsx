import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { act, fakeTimers, render } from "../../../test/render";
import { useSessionOpening } from "./useSessionOpening";

function OpeningHarness() {
  const sessionOpening = useSessionOpening();
  return (
    <div>
      <p data-testid="opening">{sessionOpening.opening ? "open" : "closed"}</p>
      <button type="button" onClick={sessionOpening.begin}>
        Begin
      </button>
      <button type="button" onClick={sessionOpening.clear}>
        Clear
      </button>
    </div>
  );
}

describe("useSessionOpening", () => {
  it("keeps a short blank and lets the last switch win", async () => {
    using _timers = fakeTimers();
    await using screen = await render(<OpeningHarness />);

    await userEvent.click(screen.getByRole("button", { name: "Begin" }));
    await expect.element(screen.getByTestId("opening")).toHaveTextContent("open");

    // A second switch replaces the first timer instead of queueing another blank.
    await act(() => vi.advanceTimersByTime(100));
    await userEvent.click(screen.getByRole("button", { name: "Begin" }));
    await act(() => vi.advanceTimersByTime(100));
    await expect.element(screen.getByTestId("opening")).toHaveTextContent("open");

    await act(() => vi.advanceTimersByTime(20));
    await expect.element(screen.getByTestId("opening")).toHaveTextContent("closed");
  });

  it("clears immediately when the session view is left", async () => {
    using _timers = fakeTimers();
    await using screen = await render(<OpeningHarness />);

    await userEvent.click(screen.getByRole("button", { name: "Begin" }));
    await userEvent.click(screen.getByRole("button", { name: "Clear" }));
    await expect.element(screen.getByTestId("opening")).toHaveTextContent("closed");

    // A cleared timer must not flip anything later.
    await act(() => vi.advanceTimersByTime(500));
    await expect.element(screen.getByTestId("opening")).toHaveTextContent("closed");
  });
});
