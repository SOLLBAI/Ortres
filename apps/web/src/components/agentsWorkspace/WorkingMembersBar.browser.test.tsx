import type { EnvironmentId } from "@t3tools/contracts";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { WorkingMembersBar, type WorkingMember } from "./WorkingMembersBar";
import { createAgent } from "./workspaceData";

const environmentId = "environment-1" as EnvironmentId;

const working = (count: number): ReadonlyArray<WorkingMember> =>
  Array.from({ length: count }, (_, index) => ({
    requestId: `r${index + 1}`,
    agent: createAgent({ name: `Kilo Code ${index + 1}` }),
    isManager: index === 0,
    stopping: false,
  }));

it("keeps a single working member as a full row, with no summary", async () => {
  const onStop = vi.fn();
  await using screen = await render(
    <WorkingMembersBar
      working={working(1)}
      environmentId={environmentId}
      onStop={onStop}
      onStopAll={() => {}}
      onOpen={() => {}}
    />,
  );

  await expect.element(screen.getByText("@Kilo Code 1")).toBeVisible();
  await expect.element(screen.getByText("(manager) is working…")).toBeVisible();
  expect(screen.getByText(/members working/).query()).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Stop Kilo Code 1" }));
  expect(onStop).toHaveBeenCalledWith("r1");
});

it("folds two members into one summary and expands to per-member Watch and Stop", async () => {
  const onStop = vi.fn();
  const onOpen = vi.fn();
  const members = working(2);
  await using screen = await render(
    <WorkingMembersBar
      working={members}
      environmentId={environmentId}
      onStop={onStop}
      onStopAll={() => {}}
      onOpen={onOpen}
    />,
  );

  await expect.element(screen.getByText("2 members working")).toBeVisible();
  expect(screen.getByText("@Kilo Code 2").query()).toBeNull();

  await userEvent.click(screen.getByRole("button", { name: /2 members working/ }));
  const list = screen.getByRole("list", { name: "Working now" });
  await expect.element(list.getByText("@Kilo Code 2")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Watch Kilo Code 2's session" }));
  expect(onOpen).toHaveBeenCalledWith(members[1]!.agent.id);
  await userEvent.click(screen.getByRole("button", { name: "Stop Kilo Code 2" }));
  expect(onStop).toHaveBeenCalledWith("r2");
  expect(onStop).toHaveBeenCalledTimes(1);

  await userEvent.click(screen.getByRole("button", { name: "Show less" }));
  await expect.element(screen.getByText("2 members working")).toBeVisible();
});

it("folds nine members to a one-line summary and keeps it open as members change", async () => {
  await using screen = await render(
    <WorkingMembersBar
      working={working(9)}
      environmentId={environmentId}
      onStop={() => {}}
      onStopAll={() => {}}
      onOpen={() => {}}
    />,
  );

  await expect.element(screen.getByText("9 members working")).toBeVisible();
  await expect.element(screen.getByText("+4")).toBeVisible();
  await expect.element(screen.getByLabelText("@Kilo Code 1 is working")).toBeVisible();
  expect(screen.getByLabelText("@Kilo Code 6 is working").query()).toBeNull();

  await userEvent.click(screen.getByRole("button", { name: /9 members working/ }));
  const list = screen.getByRole("list", { name: "Working now" });
  expect(list.getByRole("listitem").elements()).toHaveLength(9);
  await expect.element(list.getByText("@Kilo Code 9")).toBeVisible();

  // A member finishing while the list is open does not fold it again.
  await screen.rerender(
    <WorkingMembersBar
      working={working(8)}
      environmentId={environmentId}
      onStop={() => {}}
      onStopAll={() => {}}
      onOpen={() => {}}
    />,
  );
  expect(
    screen.getByRole("list", { name: "Working now" }).getByRole("listitem").elements(),
  ).toHaveLength(8);
  expect(screen.getByRole("button", { name: "Show less" }).query()).not.toBeNull();
});
