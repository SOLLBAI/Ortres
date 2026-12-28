import {
  ProviderAuthCancelInput,
  ProviderAuthCompleteInput,
  ProviderAuthRespondInput,
  ProviderAuthStartInput,
  ProviderAuthState,
  ProviderInstanceId,
  ProviderSetupError,
  ProviderSetupInput,
} from "@ortres/contracts";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const Ask = { id: Schema.Int };

/** What ortresd asks for a sign-in it runs. This server keeps what it did until the `Release`. */
export const ProviderAuthAsk = Schema.Union([
  Schema.TaggedStruct("Registered", {}),
  /** Admit no session until the release. */
  Schema.TaggedStruct("Begin", { ...Ask, operation: Schema.Literals(["start", "logout"]) }),
  Schema.TaggedStruct("StopSessions", Ask),
  Schema.TaggedStruct("Changed", { ...Ask, authenticated: Schema.Boolean }),
  Schema.TaggedStruct("Inspect", Ask),
  Schema.TaggedStruct("Agent", Ask),
  /** The turns of `AcpRegistryRuntimeCoordinator`. */
  Schema.TaggedStruct("Foreground", Ask),
  Schema.TaggedStruct("Probe", Ask),
  Schema.TaggedStruct("Release", Ask),
]);
export type ProviderAuthAsk = typeof ProviderAuthAsk.Type;

/** Why this server did not do what it was asked, in words for the user. */
export const ProviderAuthRefusal = Schema.Struct({
  operation: Schema.optionalKey(Schema.String),
  reason: Schema.optionalKey(Schema.String),
  detail: Schema.String,
});
export type ProviderAuthRefusal = typeof ProviderAuthRefusal.Type;

const Registration = { registrationId: Schema.String };

const change = <Input extends Schema.Top>(input: Input) => ({
  payload: { ownerSessionId: Schema.String, input },
  success: ProviderAuthState,
  error: ProviderSetupError,
});

/** Credentials and sign-in addresses pass through these: never log a payload or a state. */
export class OrtresdProviderAuthRpcs extends RpcGroup.make(
  /** The sign-in of one provider instance, which ortresd keeps for as long as the stream lives. */
  Rpc.make("internal.providerAuth.register", {
    payload: {
      ...Registration,
      instanceId: ProviderInstanceId,
      settings: AcpRegistrySettings,
      cwd: Schema.String,
      environment: Schema.Record(Schema.String, Schema.String),
    },
    success: ProviderAuthAsk,
    stream: true,
  }),
  Rpc.make("internal.providerAuth.answer", {
    payload: {
      ...Registration,
      id: Schema.Int,
      value: Schema.optionalKey(Schema.Unknown),
      error: Schema.optionalKey(ProviderAuthRefusal),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.providerAuth.start", change(ProviderAuthStartInput)),
  Rpc.make("internal.providerAuth.respond", change(ProviderAuthRespondInput)),
  Rpc.make("internal.providerAuth.complete", change(ProviderAuthCompleteInput)),
  Rpc.make("internal.providerAuth.cancel", change(ProviderAuthCancelInput)),
  Rpc.make("internal.providerAuth.logout", change(ProviderSetupInput)),
  Rpc.make("internal.providerAuth.subscribe", {
    payload: { ...Registration, ownerSessionId: Schema.String },
    success: ProviderAuthState,
    stream: true,
  }),
  Rpc.make("internal.providerAuth.invalidate", { payload: Registration, success: Schema.Null }),
  Rpc.make("internal.providerAuth.refreshMethods", { payload: Registration, success: Schema.Null }),
) {}
