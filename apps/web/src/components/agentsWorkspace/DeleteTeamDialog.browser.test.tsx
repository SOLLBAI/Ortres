import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { DeleteTeamDialog } from "./DeleteTeamDialog";

it("confirms a team delete with Cancel focused", async () => {
  const onConfirm = vi.fn();
  const onOpenChange = vi.fn();
  await using screen = await render(
    <DeleteTeamDialog
      open
      teamName="Development Team"
      onOpenChange={onOpenChange}
      onConfirm={onConfirm}
    />,
  );

  expect(screen.getByRole("alertdialog").element().textContent).toContain(
    "Delete Development Team?",
  );
  const cancel = screen.getByRole("button", { name: "Cancel" }).element();
  await vi.waitFor(() => expect(document.activeElement).toBe(cancel));

  await userEvent.click(screen.getByRole("button", { name: "Delete team" }));
  expect(onConfirm).toHaveBeenCalledTimes(1);
  expect(onConfirm).toHaveBeenLastCalledWith(false);

  await userEvent.click(screen.getByRole("checkbox"));
  await userEvent.click(screen.getByRole("button", { name: "Delete team" }));
  expect(onConfirm).toHaveBeenLastCalledWith(true);
});
