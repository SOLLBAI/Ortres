import {
  ProviderConsumeResetCreditResult,
  UsageLimitSourceConsumeResetCreditInput,
  UsageLimitSourceError,
  UsageLimitSourceSnapshots,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

/** The usage limits of hubs and quota endpoints, which ortresd owns: see OrtresdUsageLimits.ts. */
export class OrtresdUsageLimitsRpcs extends RpcGroup.make(
  // Holds the sources' keys: never log this payload.
  Rpc.make("internal.usageLimits.settings", {
    payload: { settings: Schema.Unknown },
    success: Schema.Null,
  }),
  Rpc.make("internal.usageLimits.current", { success: UsageLimitSourceSnapshots }),
  Rpc.make("internal.usageLimits.refresh", { success: UsageLimitSourceSnapshots }),
  Rpc.make("internal.usageLimits.changes", { success: UsageLimitSourceSnapshots, stream: true }),
  Rpc.make("internal.usageLimits.consume", {
    payload: UsageLimitSourceConsumeResetCreditInput,
    success: ProviderConsumeResetCreditResult,
    error: UsageLimitSourceError,
  }),
) {}
