import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as SourceControlBuiltInDrivers from "../sourceControl/builtInDrivers.ts";

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Struct({ host: Schema.String, rejected: Schema.optionalKey(Schema.String) }),
);

const decodeSave = Schema.decodeUnknownEffect(
  Schema.Struct({ host: Schema.String, session: Schema.NullOr(Schema.String) }),
);

/** All ortresd learns of a failure: a cause can quote the request, which holds the refresh token. */
const FAILED = "Could not read the GitHub app sign-in";
const NOT_SAVED = "Could not save the GitHub app sign-in";

/**
 * Hands ortresd the GitHub app token, and saves what its sign-in and sign-out got. Only this server
 * refreshes and writes the session: a refresh retires the old refresh token, so a second writer
 * would sign the user out.
 */
export const makeHandlers = Effect.gen(function* () {
  const drivers = yield* SourceControlBuiltInDrivers.SourceControlDrivers;
  const appToken = drivers.find(({ driver }) => driver.kind === "github")?.instance.appToken;
  const scope = yield* Effect.scope;
  return {
    githubAppToken: Effect.fn("OrtresdGitHubAppTokens.githubAppToken")(
      function* (payload: unknown) {
        if (appToken === undefined) return yield* Effect.die(FAILED);
        const { host, rejected } = yield* decodeRequest(payload);
        // In the server's scope: a request that times out, or a dropped socket, must not stop a
        // refresh between GitHub's answer and the save.
        const refresh = yield* Effect.gen(function* () {
          if (rejected !== undefined) yield* appToken.invalidate(host, rejected);
          return { token: Option.getOrNull(yield* appToken.token(host)) };
        }).pipe(Effect.forkIn(scope));
        return yield* Fiber.join(refresh);
      },
      Effect.catchCause(() => Effect.die(FAILED)),
    ),
    githubAppSaveSignIn: Effect.fn("OrtresdGitHubAppTokens.githubAppSaveSignIn")(
      function* (payload: unknown) {
        if (appToken === undefined) return yield* Effect.die(NOT_SAVED);
        const { host, session } = yield* decodeSave(payload);
        // In the server's scope: a dropped socket must not stop a write halfway.
        const save = yield* appToken.save(host, session).pipe(Effect.forkIn(scope));
        yield* Fiber.join(save);
        return null;
      },
      Effect.catchCause(() => Effect.die(NOT_SAVED)),
    ),
  };
});
