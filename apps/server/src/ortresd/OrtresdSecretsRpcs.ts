import { SecretReference } from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

/** The one resolver of secrets, in ortresd: see `layer` in ../secrets/SecretResolver.ts. */
export class OrtresdSecretsRpcs extends RpcGroup.make(
  // Answers with secrets: never log it.
  Rpc.make("internal.secrets.read", {
    payload: {
      references: Schema.Array(SecretReference),
      fresh: Schema.Boolean,
      /** `secretProviders` of the settings, which ortresd cannot read under a managed policy. */
      secretProviders: Schema.Unknown,
    },
    success: Schema.Array(Schema.NullOr(Schema.String)),
  }),
  Rpc.make("internal.secrets.invalidate", {
    /** Null forgets every one. */
    payload: { references: Schema.NullOr(Schema.Array(SecretReference)) },
    success: Schema.Null,
  }),
) {}
