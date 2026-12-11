import type { DesktopMemoryPressure, DesktopMemoryPressureLevel } from "@ortres/contracts";
import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";

import { clearUnusedPreviewCachesOnPressure } from "./memoryPressure.ts";

const pressure = (level: DesktopMemoryPressureLevel): DesktopMemoryPressure => ({
  level,
  freeBytes: 0,
  totalBytes: 0,
  appWorkingSetBytes: 0,
  sampledAtUnixMs: 0,
});

it.effect("clears unused preview caches once per pressure episode", () =>
  Effect.gen(function* () {
    const clears = yield* Ref.make(0);
    const levels: ReadonlyArray<DesktopMemoryPressureLevel> = [
      "normal",
      "elevated",
      "elevated",
      "critical",
      "elevated",
      "normal",
      "elevated",
    ];

    yield* clearUnusedPreviewCachesOnPressure(
      Stream.fromIterable(levels).pipe(Stream.map(pressure)),
      Ref.update(clears, (count) => count + 1),
    );

    // One clear on the first pressure reading, none while it stays elevated or recovers from
    // critical, then one more after pressure returns to normal and rises again.
    assert.strictEqual(yield* Ref.get(clears), 2);
  }),
);

it.effect("clears unused preview caches when pressure starts at critical", () =>
  Effect.gen(function* () {
    const clears = yield* Ref.make(0);
    const levels: ReadonlyArray<DesktopMemoryPressureLevel> = [
      "normal",
      "critical",
      "critical",
      "elevated",
    ];

    yield* clearUnusedPreviewCachesOnPressure(
      Stream.fromIterable(levels).pipe(Stream.map(pressure)),
      Ref.update(clears, (count) => count + 1),
    );

    // A direct jump to critical is still the start of the episode, matching the web store.
    assert.strictEqual(yield* Ref.get(clears), 1);
  }),
);
