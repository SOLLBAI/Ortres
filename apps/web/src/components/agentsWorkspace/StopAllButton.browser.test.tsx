import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { StopAllButton } from "./StopAllButton";

it("stops only the manager, so the members it handed work to keep running", async () => {
  const stopAll = vi.fn();
  const stopManager = vi.fn();
  const screen = await render(
    <StopAllButton
      count={4}
      disabled={false}
      onConfirm={stopAll}
      only={{ name: "Kilo Code 8", onConfirm: stopManager }}
    />,
  );

  await userEvent.click(page.getByRole("button", { name: "Stop all 4 running sessions" }));
  await userEvent.click(page.getByRole("button", { name: "Stop only @Kilo Code 8" }));

  expect(stopManager).toHaveBeenCalledTimes(1);
  expect(stopAll).not.toHaveBeenCalled();
  await screen.unmount();
});

it("still stops everyone from Stop all", async () => {
  const stopAll = vi.fn();
  const stopManager = vi.fn();
  const screen = await render(
    <StopAllButton
      count={2}
      disabled={false}
      onConfirm={stopAll}
      only={{ name: "Kilo Code 8", onConfirm: stopManager }}
    />,
  );

  await userEvent.click(page.getByRole("button", { name: "Stop all 2 running sessions" }));
  await userEvent.click(page.getByRole("button", { name: "Stop all", exact: true }));

  expect(stopAll).toHaveBeenCalledTimes(1);
  expect(stopManager).not.toHaveBeenCalled();
  await screen.unmount();
});
