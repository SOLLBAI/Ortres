import {
  DeviceActionInput,
  DeviceCloseInput,
  DeviceConfigureInput,
  DeviceDetail,
  DeviceDetailInput,
  DeviceEasAccount,
  DeviceEasAccountError,
  DeviceEasAccountInput,
  DeviceError,
  DeviceHostId,
  DeviceHostSummary,
  DeviceId,
  DeviceOpenInput,
  DeviceServiceState,
  DeviceSession,
  DeviceShutdownInput,
  DeviceSimlockIdentity,
  DeviceSimlockIdentityError,
  DeviceSimlockIdentityInput,
  DeviceSummary,
  SshDeviceHostConfig,
  ThreadId,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const OnHost = Schema.Struct({ hostId: Schema.optionalKey(DeviceHostId) });
const OnDevice = Schema.Struct({ ...OnHost.fields, deviceId: DeviceId });
const InThread = { threadId: ThreadId, hostId: DeviceHostId, deviceId: DeviceId };

const HostName = Schema.Struct({ id: DeviceHostId, label: Schema.optionalKey(Schema.String) });
/** `DeviceHostAmbiguousError` and `DeviceOnOtherHostError` (../device/DeviceService.ts). */
const LocateError = Schema.Union([
  Schema.TaggedStruct("DeviceHostAmbiguousError", {
    deviceId: DeviceId,
    hosts: Schema.Array(HostName),
  }),
  Schema.TaggedStruct("DeviceOnOtherHostError", {
    deviceId: DeviceId,
    host: HostName,
    hosts: Schema.Array(HostName),
  }),
]);
export type LocateError = typeof LocateError.Type;

/** Where the hub proxy reaches a ready host. */
const HubAccess = Schema.Struct({
  hostId: DeviceHostId,
  hub: Schema.Struct({ origin: Schema.String, token: Schema.optionalKey(Schema.String) }),
  /** Whether `internal.devices.upstream` says where each request goes. */
  routes: Schema.Boolean,
});
export type HubAccess = typeof HubAccess.Type;

const changesState = { success: DeviceServiceState, error: DeviceError } as const;

/** The device service, which runs in ortresd: see OrtresdDevices.ts. */
export class OrtresdDevicesRpcs extends RpcGroup.make(
  /** The device settings with their secrets, and what ortresd cannot know of this process. */
  Rpc.make("internal.devices.settings", {
    payload: {
      revision: Schema.Number,
      settings: Schema.Unknown,
      baseDir: Schema.String,
      process: Schema.Struct({ executablePath: Schema.String, isExecutable: Schema.Boolean }),
      environment: Schema.Record(Schema.String, Schema.String),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.devices.testHost", {
    payload: SshDeviceHostConfig,
    success: DeviceHostSummary,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.easAccount", {
    payload: DeviceEasAccountInput,
    success: DeviceEasAccount,
    error: DeviceEasAccountError,
  }),
  Rpc.make("internal.devices.simlockIdentity", {
    payload: DeviceSimlockIdentityInput,
    success: DeviceSimlockIdentity,
    error: DeviceSimlockIdentityError,
  }),
  Rpc.make("internal.devices.agentTarget", {
    payload: InThread,
    success: Schema.Struct({
      agentDeviceId: Schema.NullOr(Schema.String),
      session: Schema.String,
      args: Schema.Array(Schema.String),
      installDirectory: Schema.optionalKey(Schema.String),
    }),
    error: DeviceError,
  }),
  Rpc.make("internal.devices.agentLauncher", {
    payload: { ...InThread, targetArgs: Schema.Array(Schema.String) },
    success: Schema.NullOr(Schema.String),
    error: DeviceError,
  }),
  Rpc.make("internal.devices.state", { success: DeviceServiceState }),
  /** The state now, then after each change. */
  Rpc.make("internal.devices.stream", { success: DeviceServiceState, stream: true }),
  Rpc.make("internal.devices.configure", { payload: DeviceConfigureInput, ...changesState }),
  Rpc.make("internal.devices.list", changesState),
  Rpc.make("internal.devices.updateTool", {
    payload: { tool: Schema.Literals(["hub", "agent"]) },
    ...changesState,
  }),
  Rpc.make("internal.devices.inspect", { success: DeviceServiceState }),
  Rpc.make("internal.devices.retryHost", { payload: { hostId: DeviceHostId }, ...changesState }),
  Rpc.make("internal.devices.open", {
    payload: {
      input: DeviceOpenInput,
      context: Schema.optionalKey(
        Schema.Struct({ workspaceRoot: Schema.optionalKey(Schema.String) }),
      ),
    },
    success: DeviceSession,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.close", {
    payload: DeviceCloseInput,
    success: Schema.Null,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.shutdown", {
    payload: DeviceShutdownInput,
    success: Schema.Null,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.detail", {
    payload: DeviceDetailInput,
    success: DeviceDetail,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.action", {
    payload: DeviceActionInput,
    success: DeviceDetail,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.screenshot", {
    payload: OnDevice,
    success: Schema.Struct({ device: DeviceSummary, png: Schema.Uint8ArrayFromBase64Url }),
    error: DeviceError,
  }),
  Rpc.make("internal.devices.locateDevice", {
    payload: OnDevice,
    success: Schema.NullOr(DeviceSummary),
    error: LocateError,
  }),
  Rpc.make("internal.devices.locateSession", {
    payload: { ...OnDevice.fields, threadId: ThreadId },
    success: Schema.NullOr(DeviceSession),
    error: LocateError,
  }),
  Rpc.make("internal.devices.readiness", {
    payload: OnHost,
    success: HubAccess,
    error: DeviceError,
  }),
  Rpc.make("internal.devices.readinessIfSupported", {
    payload: OnHost,
    success: Schema.NullOr(HubAccess),
    error: DeviceError,
  }),
  Rpc.make("internal.devices.agentReadinessIfSupported", {
    payload: OnHost,
    success: Schema.NullOr(HubAccess),
    error: DeviceError,
  }),
  Rpc.make("internal.devices.currentReadiness", {
    payload: OnHost,
    success: Schema.NullOr(HubAccess),
  }),
  /** `DeviceHostReady.upstream` of a ready host; null too when it is no longer ready. */
  Rpc.make("internal.devices.upstream", {
    payload: {
      hostId: DeviceHostId,
      path: Schema.String,
      search: Schema.Array(Schema.Tuple([Schema.String, Schema.String])),
    },
    success: Schema.NullOr(
      Schema.Struct({
        url: Schema.String,
        headers: Schema.Record(Schema.String, Schema.String),
        protocols: Schema.Array(Schema.String),
      }),
    ),
  }),
) {}
