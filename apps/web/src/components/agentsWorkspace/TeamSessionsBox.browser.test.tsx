import { expect, it } from "vite-plus/test";

import "~/index.css";

import { render } from "../../../test/render";
import { TeamSessionsBox } from "./TeamSessionsBox";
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
