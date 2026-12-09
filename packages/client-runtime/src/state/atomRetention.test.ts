import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { Atom, AtomRegistry } from "effect/reactivity";

import { countRegistryAtoms, evictIdleAtoms, listWarmAtoms } from "./atomRetention.ts";
import { PAGE_DATA_IDLE_TTL_MS } from "./threadRetention.ts";

describe("idle atom retention", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  const flush = () => vi.advanceTimersByTime(0);

  it("keeps an unmounted page atom warm until its idle TTL ends", () => {
    const registry = AtomRegistry.make();
    const builds = vi.fn(() => "tasks");
    const page = Atom.make(builds).pipe(
      Atom.setIdleTTL(PAGE_DATA_IDLE_TTL_MS),
      Atom.withLabel("page:tasks"),
    );

    const unmount = registry.mount(page);
    unmount();
    flush();
    expect(listWarmAtoms(registry).map((entry) => entry.label)).toEqual(["page:tasks"]);

    vi.advanceTimersByTime(PAGE_DATA_IDLE_TTL_MS - 60_000);
    registry.mount(page)();
    expect(builds).toHaveBeenCalledTimes(1);

    flush();
    vi.advanceTimersByTime(PAGE_DATA_IDLE_TTL_MS + 60_000);
    expect(listWarmAtoms(registry)).toEqual([]);
    expect(countRegistryAtoms(registry)).toBe(0);
  });

  it("evicts every idle atom at once, including parents freed by a dropped child", () => {
    const registry = AtomRegistry.make();
    const source = Atom.make(() => "text").pipe(
      Atom.setIdleTTL(PAGE_DATA_IDLE_TTL_MS),
      Atom.withLabel("file-text"),
    );
    const derived = Atom.make((get) => get(source).length).pipe(
      Atom.setIdleTTL(60_000),
      Atom.withLabel("file-markdown"),
    );
    const mounted = Atom.make(() => "on screen").pipe(Atom.setIdleTTL(PAGE_DATA_IDLE_TTL_MS));
    const kept = Atom.make(() => "kept").pipe(Atom.keepAlive);

    registry.mount(derived)();
    const unmountShown = registry.mount(mounted);
    registry.get(kept);
    flush();
    expect(listWarmAtoms(registry).map((entry) => entry.label)).toEqual(["file-markdown"]);

    expect(evictIdleAtoms(registry)).toBe(2);
    expect(listWarmAtoms(registry)).toEqual([]);
    expect(registry.getNodes().has(source)).toBe(false);
    expect(registry.getNodes().has(derived)).toBe(false);
    expect(registry.getNodes().has(mounted)).toBe(true);
    expect(registry.getNodes().has(kept)).toBe(true);

    // The TTL timers the evicted atoms were waiting on are cleared, so nothing fires later.
    flush();
    expect(vi.getTimerCount()).toBe(0);
    expect(registry.getNodes().has(mounted)).toBe(true);
    unmountShown();
  });

  it("rebuilds an evicted atom on the next read", () => {
    const registry = AtomRegistry.make();
    const builds = vi.fn(() => 1);
    const page = Atom.make(builds).pipe(Atom.setIdleTTL(PAGE_DATA_IDLE_TTL_MS));

    registry.mount(page)();
    flush();
    evictIdleAtoms(registry);
    registry.mount(page)();
    expect(builds).toHaveBeenCalledTimes(2);
  });

  it("does nothing on a registry without idle atoms", () => {
    const registry = AtomRegistry.make();
    expect(evictIdleAtoms(registry)).toBe(0);
    expect(listWarmAtoms(registry)).toEqual([]);
  });
});
