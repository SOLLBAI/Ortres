import { ProviderConsumeResetCreditResult, ProviderSetupError } from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

/** The claim of a reset credit, which ortresd alone sends: see OrtresdResetCredits.ts. */
export class OrtresdResetCreditsRpcs extends RpcGroup.make(
  // A Codex claim holds its environment: never log this payload.
  Rpc.make("internal.providerResetCredit.redeem", {
    payload: { instanceId: Schema.String, claim: Schema.Unknown },
    success: ProviderConsumeResetCreditResult,
    error: ProviderSetupError,
  }),
) {}
