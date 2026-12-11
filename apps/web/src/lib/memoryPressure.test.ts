import type { DesktopMemoryPressure, DesktopMemoryPressureLevel } from "@ortres/contracts";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

const { addToast, evictIdle } = vi.hoisted(() => ({
  addToast: vi.fn(),
  evictIdle: vi.fn(() => 0),
}));
vi.mock("../components/ui/toast", () => ({ toastManager: { add: addToast } }));
vi.mock("../rpc/atomRegistry", () => ({ evictIdleAppAtoms: evictIdle }));

import { runPreviewSleepPass, usePreviewSleepStore } from "../browser/previewSleepStore";
import {
  applyMemoryPressure,
  startMemoryPressureWatch,
  useMemoryPressureStore,
} from "./memoryPressure";

const reading = (level: DesktopMemoryPressureLevel): DesktopMemoryPressure => ({
  level,
  freeBytes: 1,
  totalBytes: 100,
  appWorkingSetBytes: 1,
  sampledAtUnixMs: 0,
});

describe("memory pressure", () => {
  beforeEach(() => {
    addToast.mockClear();
    evictIdle.mockClear();
    useMemoryPressureStore.setState({ pressure: null, criticalAnnounced: false });
    usePreviewSleepStore.setState({
      sleeping: {},
      lastShownAt: {},
      viewers: {},
      shownIds: new Set(),
    });
  });

  it("evicts warm atoms once when pressure first rises, and again after recovery", () => {
    applyMemoryPressure(reading("normal"));
    expect(evictIdle).not.toHaveBeenCalled();
    applyMemoryPressure(reading("elevated"));
    expect(evictIdle).toHaveBeenCalledTimes(1);
    applyMemoryPressure(reading("elevated"));
    applyMemoryPressure(reading("critical"));
    expect(evictIdle).toHaveBeenCalledTimes(1);
    applyMemoryPressure(reading("normal"));
    applyMemoryPressure(reading("critical"));
    expect(evictIdle).toHaveBeenCalledTimes(2);
  });

  it("shows the low-memory toast once per critical episode", () => {
    applyMemoryPressure(reading("elevated"));
    expect(addToast).not.toHaveBeenCalled();
    applyMemoryPressure(reading("critical"));
    applyMemoryPressure(reading("critical"));
    applyMemoryPressure(reading("critical"));
    expect(addToast).toHaveBeenCalledTimes(1);
    applyMemoryPressure(reading("elevated"));
    applyMemoryPressure(reading("critical"));
    expect(addToast).toHaveBeenCalledTimes(2);
  });

  it("follows a simulated critical reading from the desktop bridge", async () => {
    let push: ((pressure: DesktopMemoryPressure) => void) | null = null;
    const stop = startMemoryPressureWatch({
      memoryPressure: {
        get: async () => null,
        onChange: (listener) => {
          push = listener;
          return () => {
            push = null;
          };
        },
      },
    });
    push!(reading("critical"));
    push!(reading("critical"));
    expect(useMemoryPressureStore.getState().pressure?.level).toBe("critical");
    expect(addToast).toHaveBeenCalledTimes(1);
    stop();
    expect(push).toBeNull();
  });

  it("puts hidden tabs to sleep at once under pressure, ignoring the idle timeout", () => {
    const tabs = [
      { id: "shown", shown: true, pinned: false, agentActive: false },
      { id: "hidden", shown: false, pinned: false, agentActive: false },
      { id: "agent", shown: false, pinned: false, agentActive: true },
      { id: "audible", shown: false, pinned: true, agentActive: false },
    ];
    const policy = { now: 0, idleTimeoutMs: 10 * 60_000, maxLiveTabs: 4 };
    runPreviewSleepPass(tabs, policy);
    expect(Object.keys(usePreviewSleepStore.getState().sleeping)).toEqual([]);
    runPreviewSleepPass(tabs, { ...policy, sleepAllHidden: true });
    expect(Object.keys(usePreviewSleepStore.getState().sleeping).toSorted()).toEqual([
      "agent",
      "hidden",
    ]);
  });
});
