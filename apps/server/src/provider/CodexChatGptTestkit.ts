import { EnvironmentId, ProviderInstanceId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import { HttpClient, HttpClientResponse } from "effect/http";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as ProviderCredentialStore from "./ProviderCredentialStore.ts";

const ISSUER = "https://auth.openai.com";
export const REUSED = "refresh_token_reused";

/** An identity provider that takes each refresh token once, as OpenAI does. */
export const makeOpenAi = Effect.sync(() => {
  const live = new Set<string>();
  const refused: Array<string> = [];
  let renewals = 0;
  let pause:
    | { readonly spent: Deferred.Deferred<void>; readonly release: Deferred.Deferred<void> }
    | undefined;
  const renew = (token: string) => {
    if (!live.delete(token)) {
      refused.push(token);
      return Response.json({ error: REUSED }, { status: 400 });
    }
    renewals++;
    live.add(`refresh-${renewals}`);
    return Response.json({
      access_token: `access-${renewals}`,
      refresh_token: `refresh-${renewals}`,
      token_type: "Bearer",
      expires_in: 3600,
      scope: "chatgpt.tokens.use.direct",
    });
  };
  const http = HttpClient.make((request) =>
    Effect.gen(function* () {
      if (request.url.endsWith("openid-configuration"))
        return HttpClientResponse.fromWeb(
          request,
          Response.json({
            issuer: ISSUER,
            authorization_endpoint: `${ISSUER}/authorize`,
            token_endpoint: `${ISSUER}/token`,
            jwks_uri: `${ISSUER}/jwks`,
          }),
        );
      if (request.url !== `${ISSUER}/token` || request.body._tag !== "Uint8Array")
        return yield* Effect.die(`Unexpected request to ${request.url}`);
      const body = new URLSearchParams(new TextDecoder().decode(request.body.body));
      const answer = renew(body.get("refresh_token")!);
      // The token is spent by now; only the answer is held back.
      if (pause) {
        yield* Deferred.succeed(pause.spent, undefined);
        yield* Deferred.await(pause.release);
      }
      return HttpClientResponse.fromWeb(request, answer);
    }),
  );
  return {
    http,
    /** Spends a token for a process that dies before it saves the answer. */
    spend: renew,
    issue: (token: string) => void live.add(token),
    refused,
    renewals: () => renewals,
    pause: Effect.gen(function* () {
      const made = { spent: yield* Deferred.make<void>(), release: yield* Deferred.make<void>() };
      pause = made;
      return made;
    }),
  };
});

export const instanceId = ProviderInstanceId.make("managed-codex-test");
export const environmentId = EnvironmentId.make("00000000-0000-4000-8000-000000000001");

export const expiredRecord = {
  clientId: "oaiapp_test",
  accessToken: "access-0",
  refreshToken: "refresh-0",
  expiresAt: 0,
  earliestRefreshAt: null,
  scopes: ["chatgpt.tokens.use.direct"],
  subject: "user-test",
  email: "hidden@example.test",
  idToken: "identity-test",
};

/**
 * What one server process has: a secret store of its own, and so a lock of its own, over the
 * directory of the `ServerConfig` it is made with.
 */
export const makeProcess = Effect.fnUntraced(function* (http: HttpClient.HttpClient) {
  const context = yield* Layer.build(
    Layer.mergeAll(
      Layer.fresh(ServerSecretStore.layer),
      Layer.succeed(HttpClient.HttpClient, http),
      Layer.succeed(ServerEnvironment.ServerEnvironmentIdentity, {
        getEnvironmentId: Effect.succeed(environmentId),
      }),
    ),
  );
  const store = Effect.fnUntraced(function* (driver: string) {
    const { binding, get, set } = yield* ProviderCredentialStore.make(driver, instanceId);
    return {
      key: binding.key,
      read: get.pipe(
        Effect.map((bytes) =>
          Option.isNone(bytes) ? null : JSON.parse(new TextDecoder().decode(bytes.value)),
        ),
      ),
      write: (value: unknown) => set(new TextEncoder().encode(JSON.stringify(value))),
    };
  }, Effect.provide(context));
  return {
    context,
    directory: Context.get(context, ServerSecretStore.ServerSecretStore).directory!,
    sessions: yield* store("codex-chatgpt"),
    registrations: yield* store("codex-chatgpt-registration"),
  };
});
