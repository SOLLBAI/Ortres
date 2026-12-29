import { EnvironmentThemeFile, EnvironmentThemeId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import * as EnvironmentTheme from "../environmentTheme.ts";

const Appearance = Schema.Literals(["light", "dark", "system"]);
const decodeChoice = Schema.decodeUnknownOption(
  Schema.Union([
    Schema.Struct({
      themeId: EnvironmentThemeId,
      theme: Schema.optionalKey(EnvironmentThemeFile),
      appearance: Schema.optionalKey(Appearance),
    }),
    Schema.Struct({ appearance: Appearance }),
  ]),
);

/** Applies a theme for ortresd's `t3_theme_set`: this server owns the theme files and the settings. */
export const makeHandlers = Effect.gen(function* () {
  const themes = yield* EnvironmentTheme.EnvironmentThemeService;
  return {
    environmentThemeApply: Effect.fn("OrtresdThemes.environmentThemeApply")(function* (
      payload: unknown,
    ) {
      const choice = decodeChoice(payload);
      // ortresd hands the call back, and the tool here says what is wrong with it.
      if (Option.isNone(choice)) return { outcome: "unreadable" as const };
      return yield* themes.apply(choice.value).pipe(
        Effect.as({ outcome: "applied" as const }),
        Effect.catchTags({
          EnvironmentThemeRefusedError: (error) =>
            Effect.succeed({ outcome: "refused" as const, message: error.message }),
          EnvironmentThemeNotSelectedError: () =>
            Effect.succeed({ outcome: "notSelected" as const }),
        }),
      );
    }),
  };
});
