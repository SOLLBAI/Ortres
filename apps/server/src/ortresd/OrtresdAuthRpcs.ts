import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { Rpc, RpcClient, RpcGroup } from "effect/rpc";

/** Who signs clients in: see OrtresdAuth.ts and ortresd's auth/owner.rs. */
export class OrtresdAuthRpcs extends RpcGroup.make(
  // Answered before this server builds its own sign-in. ortresd has written nothing by then.
  Rpc.make("internal.auth.takeOver", {
    payload: {
      databasePath: Schema.String,
      migrationHead: Schema.Int,
      /** Why this server keeps sign-in. ortresd refuses sign-ins until it knows the owner. */
      keepReason: Schema.NullOr(Schema.String),
    },
    success: Schema.Union([
      Schema.Struct({ owner: Schema.Literal("node"), reason: Schema.String }),
      Schema.Struct({ owner: Schema.Literal("ortresd") }),
    ]),
  }),
  // Confirms that answer: only then does ortresd write.
  Rpc.make("internal.auth.begin", {
    payload: {
      environmentId: Schema.String,
      mode: Schema.String,
      host: Schema.NullOr(Schema.String),
      port: Schema.Int,
      stateDir: Schema.String,
      secretsDir: Schema.String,
      settingsPath: Schema.String,
      // Secrets of the desktop app that started this server: never log this payload.
      desktopBootstrapToken: Schema.NullOr(Schema.String),
      desktopBootstrapSecret: Schema.NullOr(Schema.String),
    },
    success: Schema.Null,
  }),
) {}

const makeAuthCalls = RpcClient.make(OrtresdAuthRpcs);

/** Another part of the client in `OrtresdInternal`. */
export class OrtresdAuthCalls extends Context.Service<
  OrtresdAuthCalls,
  Effect.Success<typeof makeAuthCalls>
>()("ortres/ortresd/OrtresdAuthRpcs/OrtresdAuthCalls") {}
