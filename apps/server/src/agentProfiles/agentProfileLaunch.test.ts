import { expect, it } from "@effect/vitest";

import { agentProfileLaunchProblem } from "./agentProfileLaunch.ts";

const reviewer = { id: "reviewer", name: "Reviewer", archivedAt: null };
const retired = { id: "retired", name: "Retired", archivedAt: "2026-01-01T00:00:00.000Z" };

it("accepts a known, unarchived profile", () => {
  expect(agentProfileLaunchProblem([reviewer], [], "reviewer")).toBeNull();
});

it("refuses an unknown profile with the discovery hint", () => {
  expect(agentProfileLaunchProblem([reviewer], [], "missing")).toBe(
    'No agent profile "missing" exists. Call t3_agent_profiles to list the available profiles.',
  );
});

it("refuses an archived profile", () => {
  expect(agentProfileLaunchProblem([reviewer, retired], [], "retired")).toBe(
    'The agent profile "Retired" is archived, so it cannot start a thread. Restore it or pick another profile.',
  );
});

it("refuses a profile file the service could not load", () => {
  expect(agentProfileLaunchProblem([reviewer], ["broken"], "broken")).toBe(
    'The agent profile "broken" is unusable. Fix or delete its file, then retry.',
  );
});
