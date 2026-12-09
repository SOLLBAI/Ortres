import type {
  DesktopBridge,
  DesktopMemoryPressure,
  DesktopMemoryPressureLevel,
} from "@t3tools/contracts";
import { msg } from "gt-react";
import { create } from "zustand";

import { toastManager } from "../components/ui/toast";
import { m } from "../i18n/messages";

interface MemoryPressureState {
  readonly pressure: DesktopMemoryPressure | null;
  /** Set once the low-memory toast is shown, until memory recovers from critical. */
  readonly criticalAnnounced: boolean;
}

export const useMemoryPressureStore = create<MemoryPressureState>()(() => ({
  pressure: null,
  criticalAnnounced: false,
}));

export function useMemoryPressureLevel(): DesktopMemoryPressureLevel {
  return useMemoryPressureStore((state) => state.pressure?.level ?? "normal");
}

export function useMemoryPressure(): DesktopMemoryPressure | null {
  return useMemoryPressureStore((state) => state.pressure);
}

/** Records a reading; the first critical one of each episode shows one low-memory toast. */
export function applyMemoryPressure(pressure: DesktopMemoryPressure): void {
  const { criticalAnnounced } = useMemoryPressureStore.getState();
  const critical = pressure.level === "critical";
  const announce = critical && !criticalAnnounced;
  useMemoryPressureStore.setState({
    pressure,
    criticalAnnounced: critical && (announce || criticalAnnounced),
  });
  if (!announce) return;
  toastManager.add({
    type: "warning",
    title: m(msg("Memory is low")),
    description: m(
      msg(
        "Hidden browser tabs are asleep, and new agents wait to start until memory frees up. Closing apps or tabs helps.",
      ),
    ),
  });
}

/** Follows the desktop host monitor's memory readings for the life of the app. */
export function startMemoryPressureWatch(
  bridge: Pick<DesktopBridge, "memoryPressure"> | undefined = window.desktopBridge,
): () => void {
  const source = bridge?.memoryPressure;
  if (!source) return () => {};
  let disposed = false;
  const unsubscribe = source.onChange((pressure) => {
    if (!disposed) applyMemoryPressure(pressure);
  });
  void source
    .get()
    .then((pressure) => {
      // A pushed reading is newer than the one this request returns.
      if (!disposed && pressure && useMemoryPressureStore.getState().pressure === null) {
        applyMemoryPressure(pressure);
      }
    })
    .catch(() => undefined);
  return () => {
    disposed = true;
    unsubscribe();
  };
}
