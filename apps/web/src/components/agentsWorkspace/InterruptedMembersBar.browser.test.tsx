import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { InterruptedMembersBar } from "./InterruptedMembersBar";
import { createAgent } from "./workspaceData";

it("shows Continue all for a team held since the app started, with no interrupted member", async () => {
  const onContinueAll = vi.fn();
  const onContinue = vi.fn();
  await using screen = await render(
    <InterruptedMembersBar
      members={[]}
      onContinue={onContinue}
      onDismiss={() => {}}
      onContinueAll={onContinueAll}
    />,
  );
  await expect
    .element(screen.getByText("The team's work is on hold since the app started"))
    .toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Continue all" }));
  expect(onContinueAll).toHaveBeenCalledTimes(1);
  expect(onContinue).not.toHaveBeenCalled();
});

it("lets the team go from Continue all even when one member waits", async () => {
  const onContinueAll = vi.fn();
  const agent = createAgent({ name: "Kilo Code 2" });
  await using screen = await render(
    <InterruptedMembersBar
      members={[{ requestId: "r1", requestIds: ["r1"], agent }]}
      onContinue={() => {}}
      onDismiss={() => {}}
      onContinueAll={onContinueAll}
    />,
  );
  await userEvent.click(screen.getByRole("button", { name: "Continue all" }));
  expect(onContinueAll).toHaveBeenCalledTimes(1);
});

it("shows nothing when no member waits and the team is not held", async () => {
  await using screen = await render(
    <InterruptedMembersBar members={[]} onContinue={() => {}} onDismiss={() => {}} />,
  );
  expect(screen.getByRole("button", { name: "Continue all" }).query()).toBeNull();
});
