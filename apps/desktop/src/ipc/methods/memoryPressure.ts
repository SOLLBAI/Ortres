import { DesktopMemoryPressure, type DesktopMemoryPressureLevel } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ElectronWindow from "../../electron/ElectronWindow.ts";
import * as DesktopHostMonitor from "../../hostMonitor/DesktopHostMonitor.ts";
import * as PreviewManager from "../../preview/Manager.ts";
import * as IpcChannels from "../channels.ts";
import * as DesktopIpc from "../DesktopIpc.ts";

export const getMemoryPressure = DesktopIpc.makeIpcMethod({
  channel: IpcChannels.GET_MEMORY_PRESSURE_CHANNEL,
  payload: Schema.Void,
  result: Schema.NullOr(DesktopMemoryPressure),
  handler: Effect.fn("desktop.ipc.memoryPressure.get")(function* () {
    const monitor = yield* DesktopHostMonitor.DesktopHostMonitor;
    return Option.getOrNull(yield* monitor.latestMemoryPressure);
  }),
});

/**
 * Clears unused preview caches as pressure first reaches `elevated`, once per episode. Later
 * elevated readings (or a recovery through critical) do not clear again until pressure is normal.
 */
export const clearUnusedPreviewCachesOnElevated = Effect.fn(
  "desktop.ipc.memoryPressure.clearUnusedPreviewCachesOnElevated",
)(function* (pressures: Stream.Stream<DesktopMemoryPressure>, clear: Effect.Effect<void>) {
  let previous: DesktopMemoryPressureLevel = "normal";
  yield* pressures.pipe(
    Stream.runForEach((pressure) => {
      const enteringElevated = previous === "normal" && pressure.level === "elevated";
      previous = pressure.level;
      return enteringElevated ? clear : Effect.void;
    }),
  );
});

/** Sends each host monitor memory reading to every window, so renderers react to its level. */
export const installMemoryPressureForwarding = Effect.fn(
  "desktop.ipc.memoryPressure.installForwarding",
)(function* () {
  const electronWindow = yield* ElectronWindow.ElectronWindow;
  const monitor = yield* DesktopHostMonitor.DesktopHostMonitor;
  const preview = yield* PreviewManager.PreviewManager;
  yield* monitor.memoryPressure.pipe(
    Stream.runForEach((pressure) =>
      electronWindow.sendAll(IpcChannels.MEMORY_PRESSURE_CHANNEL, pressure).pipe(Effect.ignore),
    ),
    Effect.forkScoped,
  );
  yield* clearUnusedPreviewCachesOnElevated(
    monitor.memoryPressure,
    preview.clearCacheWithoutGuests.pipe(Effect.ignore),
  ).pipe(Effect.forkScoped);
});
