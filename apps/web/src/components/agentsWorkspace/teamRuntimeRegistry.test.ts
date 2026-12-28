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

  it("wakes a runtime without a viewer and keeps it only while active", () => {
    const registry = createTeamRuntimeRegistry();
    registry.wake("project");
    expect(registry.mountedKeys()).toEqual(["project"]);

    // No work reports active, so the wake is not kept past the idle window.
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS);
    expect(registry.mountedKeys()).toEqual([]);

    registry.wake("project");
    registry.setActive("project", true);
    vi.advanceTimersByTime(TEAM_RUNTIME_IDLE_MS * 3);
    expect(registry.mountedKeys()).toEqual(["project"]);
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

  it("evicts at once only a loaded runtime that nothing is using", () => {
    const registry = createTeamRuntimeRegistry();
    const loaded = { localReady: true } as Parameters<typeof registry.publish>[1];
    for (const key of ["idle", "viewed", "working"]) {
      registry.wake(key);
      registry.publish(key, loaded);
    }
    const release = registry.retain("viewed");
    registry.setActive("working", true);
    // Still loading: it does not know yet whether it has work.
    registry.wake("loading");

    expect(registry.evictIdle()).toBe(1);
    expect(registry.mountedKeys()).toEqual(["viewed", "working", "loading"]);
    release();
  });
});
