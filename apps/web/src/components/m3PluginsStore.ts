import { useSyncExternalStore } from "react";

/**
 * The plugin manager's open state, shared by the app rail, the command palette, and the host that
 * renders the dialog. A tiny external store keeps the rail from importing the host.
 */
interface M3PluginsState {
  readonly managerOpen: boolean;
  readonly activeCount: number;
}

let state: M3PluginsState = { managerOpen: false, activeCount: 0 };
const listeners = new Set<() => void>();

function setState(next: M3PluginsState): void {
  state = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function openM3PluginsManager(): void {
  if (!state.managerOpen) setState({ ...state, managerOpen: true });
}

export function setM3PluginsManagerOpen(managerOpen: boolean): void {
  if (state.managerOpen !== managerOpen) setState({ ...state, managerOpen });
}

export function setM3PluginsActiveCount(activeCount: number): void {
  if (state.activeCount !== activeCount) setState({ ...state, activeCount });
}

const getSnapshot = () => state;
const getServerSnapshot = () => state;

export function useM3PluginsState(): M3PluginsState {
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
}
