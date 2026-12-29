import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as EnvironmentTheme from "../environmentTheme.ts";
import * as OrtresdThemes from "./OrtresdThemes.ts";

const applying = (apply: EnvironmentTheme.EnvironmentThemeService["Service"]["apply"]) =>
  Effect.provide(Layer.mock(EnvironmentTheme.EnvironmentThemeService)({ apply }));

it.effect("applies a theme for ortresd, and leaves one it cannot read", () => {
  const applied: Array<unknown> = [];
  return Effect.gen(function* () {
    const { environmentThemeApply } = yield* OrtresdThemes.makeHandlers;
    const theme = { name: "Mine", appearance: "dark", canvas: "#101010", accent: "#7aa2f7" };
    const choices = [{ themeId: "mine", theme, appearance: "dark" }, { appearance: "light" }];
    for (const choice of choices) {
      assert.deepEqual(yield* environmentThemeApply(choice), { outcome: "applied" });
    }
    assert.deepEqual(applied, choices);
    for (const choice of [
      {},
      { theme },
      { themeId: "No!" },
      { themeId: "mine", theme: { ...theme, canvas: "red" } },
      { themeId: "mine", appearance: "dim" },
    ]) {
      assert.deepEqual(yield* environmentThemeApply(choice), { outcome: "unreadable" });
    }
    assert.lengthOf(applied, choices.length);
  }).pipe(applying((input) => Effect.sync(() => void applied.push(input))));
});

it.effect("tells ortresd why a theme was not applied", () =>
  Effect.gen(function* () {
    const { environmentThemeApply } = yield* OrtresdThemes.makeHandlers;
    assert.deepEqual(yield* environmentThemeApply({ themeId: "gone" }), {
      outcome: "refused",
      message: 'Theme "gone" is unknown. Available: t3.',
    });
    assert.deepEqual(yield* environmentThemeApply({ appearance: "dark" }), {
      outcome: "notSelected",
    });
  }).pipe(
    applying((input) =>
      "themeId" in input
        ? Effect.fail(
            new EnvironmentTheme.EnvironmentThemeRefusedError({
              themeId: input.themeId,
              problem: "is unknown.",
              known: ["t3"],
            }),
          )
        : Effect.fail(
            new EnvironmentTheme.EnvironmentThemeNotSelectedError({ cause: "hidden-value" }),
          ),
    ),
  ),
);
