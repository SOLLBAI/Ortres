import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as SourceControlBuiltInDrivers from "../sourceControl/builtInDrivers.ts";

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Struct({ host: Schema.String, rejected: Schema.optionalKey(Schema.String) }),
);

/** All ortresd learns of a failure: a cause can quote the request, which holds the refresh token. */
const FAILED = "Could not read the GitHub app sign-in";

/**
 * Hands ortresd the GitHub app token. Only this server refreshes and saves the session, since a
 * refresh retires the old refresh token and a second writer would sign the user out. Sign-in start,
 * wait, cancel and sign-out stay here too.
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
  };
});
