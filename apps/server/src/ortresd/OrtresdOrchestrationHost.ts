import { ProviderDriverKind, ServerSettings, ServerSettingsPatch } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

import * as Settings from "../serverSettings.ts";
import * as UsageLimitSources from "../usage/UsageLimitSources.ts";

const decodePatch = Schema.decodeUnknownEffect(ServerSettingsPatch);
const encodeSettings = Schema.encodeEffect(ServerSettings);
const decodeLimit = Schema.decodeUnknownEffect(
  Schema.Struct({
    driver: ProviderDriverKind,
    endpoint: Schema.String,
    model: Schema.NullOr(Schema.String),
  }),
);

/** What the services around ortresd's orchestrator still have this server do. */
export const makeHandlers = Effect.gen(function* () {
  const settings = yield* Settings.ServerSettingsService;
  const fallback = yield* UsageLimitSources.makeResetFallback;
  return {
    // Neither the answer nor a failure may hold a secret: a schema error quotes what it refused.
    orchestrationUpdateSettings: (payload: unknown) =>
      decodePatch(payload).pipe(
        Effect.flatMap(settings.updateSettings),
        Effect.map((current) =>
          Settings.redactServerSettingsForClient(current, {
            secretReferences: true,
            httpUsageLimitSources: true,
          }),
        ),
        Effect.flatMap(encodeSettings),
        Effect.catch(() => Effect.die("The server settings could not be changed")),
      ),
    orchestrationUsageLimitResetAt: (payload: unknown) =>
      decodeLimit(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ driver, endpoint, model }) => fallback.resetAt(driver, endpoint, model)),
      ),
  };
});
