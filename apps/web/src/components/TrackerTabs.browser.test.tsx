import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { TrackerTabs } from "./TrackerTabs";

const state = vi.hoisted(() => ({ navigate: vi.fn() }));

vi.mock(import("@tanstack/react-router"), async (original) => ({
  ...(await original()),
  useNavigate: (() => state.navigate) as never,
}));

it("opens Issues assigned to me by default", async () => {
  state.navigate.mockReset();
  await using screen = await render(<TrackerTabs active="pull-requests" />);

  await userEvent.click(screen.getByRole("tab", { name: "Issues" }));

  expect(state.navigate).toHaveBeenCalledWith({
    to: "/issues",
    search: { who: "assigned", status: "open" },
  });
});

it("opens Pull requests with its remembered filters and ignores the active tab", async () => {
  state.navigate.mockReset();
  await using screen = await render(<TrackerTabs active="issues" />);

  await userEvent.click(screen.getByRole("tab", { name: "Pull requests" }));
  await userEvent.click(screen.getByRole("tab", { name: "Issues" }));

  expect(state.navigate).toHaveBeenCalledTimes(1);
  expect(state.navigate).toHaveBeenCalledWith({
    to: "/pull-requests",
    search: { involvement: "reviewing", state: "open" },
  });
});
