import { PAGE_DATA_IDLE_TTL_MS } from "@ortres/client-runtime/state/thread-retention";

import type { useAgentsWorkspace } from "./useAgentsWorkspace";

export type TeamWorkspace = ReturnType<typeof useAgentsWorkspace>;

/**
 * How long a project's runtime outlives its last work and its last viewer. It holds the team's
 * snapshot, so a quick return to the Agents page needs no server read.
 */
export const TEAM_RUNTIME_IDLE_MS = PAGE_DATA_IDLE_TTL_MS;

interface Entry {
  readonly key: string;
  viewers: number;
  active: boolean;
  openConversationId: string | null;
  workspace: TeamWorkspace | null;
  idleTimer: ReturnType<typeof setTimeout> | null;
}

export interface TeamRuntimeRegistry {
  /** A view of the project wants its runtime; call the result when the view goes away. */
  retain(key: string): () => void;
  /** Start a runtime without a viewer, for work a reload left behind; it idles out if none is active. */
  wake(key: string): void;
  /** The runtime reports whether its team has work going, which keeps it mounted. */
  setActive(key: string, active: boolean): void;
  setOpenConversation(key: string, conversationId: string | null): void;
  publish(key: string, workspace: TeamWorkspace): void;
  /** Unmount now every runtime that is only waiting out its idle time; returns how many. */
  evictIdle(): number;
  mountedKeys(): ReadonlyArray<string>;
  workspace(key: string): TeamWorkspace | null;
  openConversation(key: string): string | null;
  subscribe(listener: () => void): () => void;
}

export function createTeamRuntimeRegistry(idleMs = TEAM_RUNTIME_IDLE_MS): TeamRuntimeRegistry {
  const entries = new Map<string, Entry>();
  const listeners = new Set<() => void>();
  let keys: ReadonlyArray<string> = [];

  const emit = () => {
    for (const listener of listeners) listener();
  };
  const changeKeys = () => {
    keys = [...entries.keys()];
    emit();
  };

  const settle = (entry: Entry) => {
    const idle = entry.viewers === 0 && !entry.active;
    if (!idle) {
      if (entry.idleTimer !== null) clearTimeout(entry.idleTimer);
      entry.idleTimer = null;
      return;
    }
    if (entry.idleTimer !== null) return;
    entry.idleTimer = setTimeout(() => {
      entry.idleTimer = null;
      if (entries.get(entry.key) !== entry || entry.viewers > 0 || entry.active) return;
      entries.delete(entry.key);
      changeKeys();
    }, idleMs);
  };

  const ensure = (key: string): Entry => {
    const existing = entries.get(key);
    if (existing !== undefined) return existing;
    const entry: Entry = {
      key,
      viewers: 0,
      active: false,
      openConversationId: null,
      workspace: null,
      idleTimer: null,
    };
    entries.set(key, entry);
    changeKeys();
    return entry;
  };

  return {
    evictIdle() {
      let evicted = 0;
      for (const entry of entries.values()) {
        // Until its copy has loaded, a runtime cannot know whether it has work.
        if (entry.viewers > 0 || entry.active || entry.workspace?.localReady !== true) continue;
        if (entry.idleTimer !== null) clearTimeout(entry.idleTimer);
        entries.delete(entry.key);
        evicted += 1;
      }
      if (evicted > 0) changeKeys();
      return evicted;
    },
    retain(key) {
      const entry = ensure(key);
      entry.viewers += 1;
      settle(entry);
      let released = false;
      return () => {
        if (released) return;
        released = true;
        entry.viewers = Math.max(0, entry.viewers - 1);
        if (entries.get(key) === entry) settle(entry);
      };
    },
    wake(key) {
      settle(ensure(key));
    },
    setActive(key, active) {
      const entry = entries.get(key);
      if (entry === undefined || entry.active === active) return;
      entry.active = active;
      settle(entry);
    },
    setOpenConversation(key, conversationId) {
      const entry = entries.get(key);
      if (entry === undefined || entry.openConversationId === conversationId) return;
      entry.openConversationId = conversationId;
      emit();
    },
    publish(key, workspace) {
      const entry = entries.get(key);
      if (entry === undefined || entry.workspace === workspace) return;
      entry.workspace = workspace;
      emit();
    },
    mountedKeys: () => keys,
    workspace: (key) => entries.get(key)?.workspace ?? null,
    openConversation: (key) => entries.get(key)?.openConversationId ?? null,
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

export const teamRuntimeRegistry = createTeamRuntimeRegistry();
