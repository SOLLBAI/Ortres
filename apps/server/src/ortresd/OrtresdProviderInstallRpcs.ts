import {
  ProviderInstallCancelInput,
  ProviderInstallState,
  ProviderSetupError,
  ProviderSetupInput,
} from "@ortres/contracts";
import { Rpc, RpcGroup } from "effect/rpc";

/** With ortresd as the owner of the managed runtimes, Node installs and removes nothing itself. */
export class OrtresdProviderInstallRpcs extends RpcGroup.make(
  Rpc.make("internal.providerInstall.start", {
    payload: ProviderSetupInput,
    success: ProviderInstallState,
    error: ProviderSetupError,
  }),
  Rpc.make("internal.providerInstall.cancel", {
    payload: ProviderInstallCancelInput,
    success: ProviderInstallState,
    error: ProviderSetupError,
  }),
  Rpc.make("internal.providerInstall.remove", {
    payload: ProviderSetupInput,
    success: ProviderInstallState,
    error: ProviderSetupError,
  }),
  Rpc.make("internal.providerInstall.subscribe", {
    payload: ProviderSetupInput,
    success: ProviderInstallState,
    error: ProviderSetupError,
    stream: true,
  }),
) {}
