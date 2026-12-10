import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";
import { render } from "../../../test/render";

vi.mock("~/state/managedPolicy", () => ({ useManagedPolicy: () => undefined }));

import { TeamAccessMenu } from "./TeamAccessMenu";

describe("TeamAccessMenu", () => {
  it("shows Mixed while members differ and sets a level for the team", async () => {
    const onChange = vi.fn();
    await using screen = await render(
      <TeamAccessMenu value="mixed" memberCount={3} environmentId="env" onChange={onChange} />,
    );
    const trigger = screen.getByRole("button", { name: "Team access: Mixed access" });
    await userEvent.click(trigger);
    await userEvent.click(page.getByRole("menuitemradio", { name: /^Supervised/ }));
    expect(onChange).toHaveBeenCalledWith("manual");
  });
});
