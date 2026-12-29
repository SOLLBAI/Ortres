import { RegistryContext } from "@effect/atom-react";
import { evictIdleAtoms } from "@ortres/client-runtime/state/atom-retention";
import { type Atom, AtomRegistry } from "effect/reactivity";
import { createElement } from "react";

import { teamRuntimeRegistry } from "../components/agentsWorkspace/teamRuntimeRegistry";

export const appAtomRegistry = AtomRegistry.make();

/**
 * "Evict idle": turns everything warm cold at once. Idle team runtimes unmount and data kept only
 * for its idle TTL is dropped, to be read again on next use. The hook point for a memory-pressure
 * signal. Returns the count dropped.
 */
export function evictIdleAppAtoms(): number {
  return teamRuntimeRegistry.evictIdle() + evictIdleAtoms(appAtomRegistry);
}

export function AppAtomRegistryProvider({ children }: React.PropsWithChildren) {
  return createElement(RegistryContext.Provider, { value: appAtomRegistry }, children);
}

/**
 * Calls `listener` with each value after the current one. A bare `subscribe` never computes a
 * derived atom nobody has read, so it never learns its parents and never fires.
 */
export function subscribeAtomChanges<A>(
  atom: Atom.Atom<A>,
  listener: (value: A) => void,
): () => void {
  let current = true;
  return appAtomRegistry.subscribe(
    atom,
    (value) => {
      if (current) {
        current = false;
        return;
      }
      listener(value);
    },
    { immediate: true },
  );
}
