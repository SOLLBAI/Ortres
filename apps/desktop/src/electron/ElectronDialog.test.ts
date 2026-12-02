import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import { vi } from "vite-plus/test";

const { showOpenDialog } = vi.hoisted(() => ({ showOpenDialog: vi.fn() }));

vi.mock("electron", () => ({ dialog: { showOpenDialog } }));

import * as ElectronDialog from "./ElectronDialog.ts";

const makeOpenDialogResult = (filePaths: readonly string[]) => ({
  canceled: false,
  filePaths: [...filePaths],
});

const layerTest = Layer.succeed(ElectronDialog.ElectronDialog, ElectronDialog.make);

describe("ElectronDialog.pickFolder", () => {
  it.effect("opens one dialog when two pickers are requested at once", () =>
    Effect.gen(function* () {
      showOpenDialog.mockReset();
      showOpenDialog.mockResolvedValue(makeOpenDialogResult(["/one"]));

      const dialog = yield* ElectronDialog.ElectronDialog;
      const [first, second] = yield* Effect.all(
        [
          dialog.pickFolder({ owner: Option.none(), defaultPath: Option.none() }),
          dialog.pickFolder({ owner: Option.none(), defaultPath: Option.none() }),
        ],
        { concurrency: 2 },
      );

      assert.deepEqual(first, Option.some("/one"));
      // The second opener never showed a dialog, so it reads as a cancellation.
      assert.isTrue(Option.isNone(second));
      assert.equal(showOpenDialog.mock.calls.length, 1);
    }).pipe(Effect.provide(layerTest)),
  );

  it.effect("opens a fresh dialog once the previous one closed", () =>
    Effect.gen(function* () {
      showOpenDialog.mockReset();
      showOpenDialog.mockResolvedValue(makeOpenDialogResult(["/one"]));

      const dialog = yield* ElectronDialog.ElectronDialog;
      const first = yield* dialog.pickFolder({ owner: Option.none(), defaultPath: Option.none() });
      assert.deepEqual(first, Option.some("/one"));

      showOpenDialog.mockResolvedValue(makeOpenDialogResult(["/two"]));
      const second = yield* dialog.pickFolder({ owner: Option.none(), defaultPath: Option.none() });

      assert.deepEqual(second, Option.some("/two"));
      assert.equal(showOpenDialog.mock.calls.length, 2);
    }).pipe(Effect.provide(layerTest)),
  );
});
