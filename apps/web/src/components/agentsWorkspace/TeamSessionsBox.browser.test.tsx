import { ProviderDriverKind } from "@ortres/contracts";
import { expect, it, vi } from "vite-plus/test";

import "~/index.css";

import { render } from "../../../test/render";
import { TeamSessionsBox } from "./TeamSessionsBox";

// The default thread title is "<team> · <member>"; the row must not echo it.
vi.mock("~/state/entities", async (importOriginal) => {
  const actual = await importOriginal<typeof import("~/state/entities")>();
  return {
    ...actual,
    useQuietThreadShell: (ref: { threadId: string } | null) =>
      ref?.threadId === "t-default" || ref?.threadId === "t-renamed"
        ? {
            title: ref.threadId === "t-default" ? "Develop Team · Kilo Code 2" : "Fix the sidebar",
            runtime: null,
            hasPendingApprovals: false,
            hasPendingUserInput: false,
          }
        : null,
  };
});
import type { TeamSession } from "./workspaceChat";

it("uses the duty-cycled, reduced-motion-safe pulse for running sessions", async () => {
  const session: TeamSession = {
    agentId: "member",
    threadId: null,
    name: "Member",
    color: "blue",
    runtime: "Replay",
    role: "Developer",
    badge: null,
    status: "running",
    taskTitle: null,
    progress: 0,
    startedAt: null,
  };

  await using screen = await render(
    <TeamSessionsBox
      sessions={[session]}
      teamName="Develop Team"
      onOpen={() => {}}
      onPause={() => {}}
      onResume={() => {}}
    />,
  );

  const runningDot = screen.container.querySelector('[data-activity="running"]');
  expect(runningDot?.className).toContain("motion-safe:animate-status-pulse");
  expect(runningDot?.className).not.toContain("animate-pulse");
  expect(runningDot?.className).not.toContain("motion-safe:animate-pulse");
});

it("shows the model for an idle member instead of the default thread title", async () => {
  const session: TeamSession = {
    agentId: "member",
    threadId: "t-default",
    name: "Kilo Code 2",
    color: "blue",
    runtime: "Kilo Code · muse-ember-1.1",
    model: "muse-ember-1.1",
    provider: {
      id: "kilo",
      label: "Kilo Code",
      models: [],
      driverKind: ProviderDriverKind.make("codex"),
    },
    role: "Member",
    badge: null,
    status: "idle",
    taskTitle: null,
    progress: 0,
    startedAt: null,
  };

  await using screen = await render(
    <TeamSessionsBox
      sessions={[session]}
      teamName="Develop Team"
      environmentId="env"
      onOpen={() => {}}
      onPause={() => {}}
      onResume={() => {}}
    />,
  );

  // The provider's name is the logo's accessible label; the row itself shows only the model.
  await expect.element(screen.getByLabelText("Kilo Code")).toBeVisible();
  await expect.element(screen.getByText("muse-ember-1.1")).toBeVisible();
  // The state is said in words, before the model.
  await expect.element(screen.getByText("Idle ·")).toBeVisible();
  // The generic role label no longer repeats on every member row.
  expect(screen.getByText("Member").query()).toBeNull();
  expect(screen.getByText(/Develop Team .* Kilo Code 2/).query()).toBeNull();
});

it("shows a renamed thread title instead of provider and model", async () => {
  const session: TeamSession = {
    agentId: "member",
    threadId: "t-renamed",
    name: "Kilo Code 2",
    color: "blue",
    runtime: "Kilo Code · muse-ember-1.1",
    role: "Member",
    badge: null,
    status: "idle",
    taskTitle: null,
    progress: 0,
    startedAt: null,
  };

  await using screen = await render(
    <TeamSessionsBox
      sessions={[session]}
      teamName="Develop Team"
      environmentId="env"
      onOpen={() => {}}
      onPause={() => {}}
      onResume={() => {}}
    />,
  );

  await expect.element(screen.getByText("Fix the sidebar")).toBeVisible();
  expect(screen.getByText(/muse-ember-1\.1/).query()).toBeNull();
});
