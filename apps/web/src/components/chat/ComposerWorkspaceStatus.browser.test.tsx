import "~/index.css";

import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { ComposerWorkspaceStatus } from "./ComposerWorkspaceStatus";

it("names the branch and worktree and opens the existing controls", async () => {
  const onOpenControls = vi.fn();
  await using screen = await render(
    <ComposerWorkspaceStatus
      branch="fix/agents"
      worktreePath="/tmp/agents"
      isRepo
      onOpenControls={onOpenControls}
    />,
  );

  const status = screen.getByTestId("composer-workspace-status");
  expect(status.element().textContent).toContain("fix/agents");
  expect(status.element().textContent).toContain("Current worktree");
  await status.click();
  expect(onOpenControls).toHaveBeenCalledOnce();
});

it("names a detached HEAD by its short commit", async () => {
  await using screen = await render(
    <ComposerWorkspaceStatus
      branch={null}
      headCommit="abcdef1234567890"
      worktreePath={null}
      isRepo
      onOpenControls={() => {}}
    />,
  );

  const status = screen.getByTestId("composer-workspace-status");
  expect(status.element().textContent).toContain("Detached HEAD");
  expect(status.element().textContent).toContain("abcdef1");
  expect(status.element().textContent).toContain("Current checkout");
});

it("reports a folder that is not a repository", async () => {
  await using screen = await render(
    <ComposerWorkspaceStatus
      branch={null}
      worktreePath={null}
      isRepo={false}
      onOpenControls={() => {}}
    />,
  );

  await expect.element(screen.getByText("Not a Git repository")).toBeVisible();
});
