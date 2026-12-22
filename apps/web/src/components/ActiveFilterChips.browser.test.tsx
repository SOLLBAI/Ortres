import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { ActiveFilterChips } from "./ActiveFilterChips";

it("takes off one filter, or all of them", async () => {
  const removeClosed = vi.fn();
  const removeMine = vi.fn();
  const onClear = vi.fn();
  await using screen = await render(
    <ActiveFilterChips
      filters={[
        { key: "state", label: "Closed", remove: removeClosed },
        { key: "involvement", label: "Mine", remove: removeMine },
      ]}
      onClear={onClear}
    />,
  );

  await userEvent.click(screen.getByRole("button", { name: "Remove filter: Mine" }));
  expect(removeMine).toHaveBeenCalledOnce();
  expect(removeClosed).not.toHaveBeenCalled();

  await userEvent.click(screen.getByRole("button", { name: "Clear all" }));
  expect(onClear).toHaveBeenCalledOnce();
});
