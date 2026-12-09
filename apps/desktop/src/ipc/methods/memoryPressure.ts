import { DesktopMemoryPressure } from "@t3tools/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ElectronWindow from "../../electron/ElectronWindow.ts";
import * as DesktopHostMonitor from "../../hostMonitor/DesktopHostMonitor.ts";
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

/** Sends each host monitor memory reading to every window, so renderers react to its level. */
export const installMemoryPressureForwarding = Effect.fn(
  "desktop.ipc.memoryPressure.installForwarding",
)(function* () {
  const electronWindow = yield* ElectronWindow.ElectronWindow;
  const monitor = yield* DesktopHostMonitor.DesktopHostMonitor;
  yield* monitor.memoryPressure.pipe(
    Stream.runForEach((pressure) =>
      electronWindow.sendAll(IpcChannels.MEMORY_PRESSURE_CHANNEL, pressure).pipe(Effect.ignore),
    ),
    Effect.forkScoped,
  );
});
