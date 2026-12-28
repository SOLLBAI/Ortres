import type { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";

import type * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import type * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import type { makeCodexChatGptAuth } from "./CodexChatGptAuth.ts";
import type * as ProviderCredentialStore from "./ProviderCredentialStore.ts";

export type CodexChatGptAuth = Effect.Success<ReturnType<typeof makeCodexChatGptAuth>>;

/** Who is signed in, without a token. */
export const CodexChatGptProfile = Schema.Struct({
  clientId: Schema.String,
  email: Schema.NullOr(Schema.String),
  scopes: Schema.Array(Schema.String),
  /** Changes with each sign-in, and not with a renewal. */
  profileKey: Schema.String,
});

export const CodexChatGptAccess = Schema.Struct({
  accessToken: Schema.String,
  profileKey: Schema.String,
});
export type CodexChatGptAccess = typeof CodexChatGptAccess.Type;

/** What managed Codex uses of a ChatGPT sign-in, whichever process keeps it. */
export interface CodexChatGptConnection {
  readonly controller: ProviderAuthController;
  readonly read: Effect.Effect<Option.Option<typeof CodexChatGptProfile.Type>, ProviderSetupError>;
  /** An access token, renewed if it is about to expire. */
  readonly access: Effect.Effect<CodexChatGptAccess, ProviderSetupError>;
}

export const codexChatGptConnection = (auth: CodexChatGptAuth): CodexChatGptConnection => ({
  controller: auth.controller,
  read: Effect.gen(function* () {
    const saved = yield* auth.read;
    if (Option.isNone(saved)) return Option.none();
    const { clientId, email, scopes } = saved.value;
    return Option.some({
      clientId,
      email,
      scopes,
      profileKey: yield* auth.profileKey(saved.value),
    });
  }),
  access: Effect.gen(function* () {
    const credentials = yield* auth.access;
    return {
      accessToken: credentials.accessToken,
      profileKey: yield* auth.profileKey(credentials),
    };
  }),
});

type StoreServices = Effect.Services<ReturnType<typeof ProviderCredentialStore.make>>;

/**
 * Optional: has another process keep the ChatGPT sign-ins of managed Codex. A refresh token works
 * once, so everything in this process that needs an access token asks here first.
 */
export class CodexChatGptAuthHost extends Context.Service<
  CodexChatGptAuthHost,
  {
    /** `inProcess` makes what this process has without it, once nobody else keeps the sign-in. */
    readonly make: <R>(
      options: { readonly instanceId: ProviderInstanceId; readonly defaultReturnUrl: string },
      inProcess: Effect.Effect<CodexChatGptAuth, never, R>,
    ) => Effect.Effect<
      CodexChatGptConnection,
      never,
      | R
      | Scope.Scope
      | StoreServices
      | ServerSecretStore.ServerSecretStore
      | ServerEnvironment.ServerEnvironmentIdentity
    >;
    /** The token of a session that was started with `profileKey`. */
    readonly accessFor: <R>(
      session: { readonly instanceId: ProviderInstanceId; readonly profileKey: string },
      inThisProcess: Effect.Effect<CodexChatGptAccess, ProviderSetupError, R>,
    ) => Effect.Effect<CodexChatGptAccess, ProviderSetupError, R>;
  }
>()("ortres/provider/CodexChatGptAuthHost") {}
