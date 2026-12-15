import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as DesktopAppSettings from "../../settings/DesktopAppSettings.ts";
import * as DesktopTray from "../../window/DesktopTray.ts";
import * as IpcChannels from "../channels.ts";
import { makeIpcMethod, makeSyncIpcMethod } from "../DesktopIpc.ts";

export const getKeepRunningInBackground = makeSyncIpcMethod({
  channel: IpcChannels.GET_KEEP_RUNNING_IN_BACKGROUND_CHANNEL,
  result: Schema.Boolean,
  handler: Effect.fn("desktop.ipc.background.get")(function* () {
    const appSettings = yield* DesktopAppSettings.DesktopAppSettings;
    return (yield* appSettings.get).keepRunningInBackground;
  }),
});

export const setKeepRunningInBackground = makeIpcMethod({
  channel: IpcChannels.SET_KEEP_RUNNING_IN_BACKGROUND_CHANNEL,
  payload: Schema.Boolean,
  result: Schema.Void,
  handler: Effect.fn("desktop.ipc.background.set")(function* (enabled) {
    const appSettings = yield* DesktopAppSettings.DesktopAppSettings;
    yield* appSettings.setKeepRunningInBackground(enabled);
    yield* (yield* DesktopTray.DesktopTray).sync;
  }),
});
