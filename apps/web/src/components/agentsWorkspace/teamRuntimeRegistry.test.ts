import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { createTeamRuntimeRegistry, TEAM_RUNTIME_IDLE_MS } from "./teamRuntimeRegistry";

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("team runtimes", () => {
  it("stay mounted while work is active and unmount after idle", () => {
    const registry = createTeamRuntimeRegistry();
    const release = registry.retain("project");
    expect(registry.mountedKeys()).toEqual(["project"]);

    registry.setActive("project", true);
    // Leaving the Agents page does not stop a team that is working.
    release();
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS * 3);
    expect(registry.mountedKeys()).toEqual(["project"]);

    registry.setActive("project", false);
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS - 1);
    expect(registry.mountedKeys()).toEqual(["project"]);
    vi.advanceTimersByTime(1);
    expect(registry.mountedKeys()).toEqual([]);
  });

  it("stays mounted while the page is open, even with no work", () => {
    const registry = createTeamRuntimeRegistry();
    const release = registry.retain("project");
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS * 2);
    expect(registry.mountedKeys()).toEqual(["project"]);
    release();
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS);
    expect(registry.mountedKeys()).toEqual([]);
  });

  it("cancels the idle unmount when work or a viewer comes back", () => {
    const registry = createTeamRuntimeRegistry();
    registry.retain("project")();
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS / 2);
    registry.setActive("project", true);
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS);
    expect(registry.mountedKeys()).toEqual(["project"]);

    registry.setActive("project", false);
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS / 2);
    const release = registry.retain("project");
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS);
    expect(registry.mountedKeys()).toEqual(["project"]);
    release();
  });
});
