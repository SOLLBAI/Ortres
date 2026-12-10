import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import type { WorkspaceAgent } from "./types";
import { WorkingMembersBar } from "./WorkingMembersBar";

const agent = (id: string, name: string, pausedByUser = false) =>
  ({ id, name, pausedByUser }) as unknown as WorkspaceAgent;

it("offers Pause next to Stop and reports the paused state", async () => {
  const onStop = vi.fn();
  const onTogglePaused = vi.fn();
  await using screen = await render(
    <WorkingMembersBar
      working={[
        { requestId: "r1", agent: agent("dev", "Dev"), isManager: false, stopping: false },
        {
          requestId: "r2",
          agent: agent("held", "Held", true),
          isManager: false,
          stopping: false,
        },
      ]}
      onStop={onStop}
      onTogglePaused={onTogglePaused}
    />,
  );

  const pause = screen.getByRole("button", { name: "Pause Dev" });
  await expect.element(pause).toBeVisible();
  await expect.element(pause).toHaveAttribute("aria-pressed", "false");
  await userEvent.click(pause);
  expect(onTogglePaused).toHaveBeenCalledWith("dev");

  const resume = screen.getByRole("button", { name: "Resume Held" });
  await expect.element(resume).toHaveAttribute("aria-pressed", "true");
  await expect.element(page.getByText("Paused")).toBeVisible();
  await userEvent.click(resume);
  expect(onTogglePaused).toHaveBeenCalledWith("held");

  await userEvent.click(screen.getByRole("button", { name: "Stop Dev" }));
  expect(onStop).toHaveBeenCalledWith("r1");
});
