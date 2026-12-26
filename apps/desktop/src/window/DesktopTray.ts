import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";

import * as Electron from "electron";
import { msg } from "gt-i18n";

import * as DesktopAssets from "../app/DesktopAssets.ts";
import * as DesktopEnvironment from "../app/DesktopEnvironment.ts";
import * as DesktopState from "../app/DesktopState.ts";
import { makeComponentLogger } from "../app/DesktopObservability.ts";
import * as ElectronApp from "../electron/ElectronApp.ts";
import { m, onLocaleChange } from "../i18n/messages.ts";
import * as DesktopAppSettings from "../settings/DesktopAppSettings.ts";
import * as DesktopWindow from "./DesktopWindow.ts";

/**
 * The tray icon that reopens or quits the app once its last window is closed. Windows and Linux
 * only: macOS keeps a closed app in the Dock.
 */
export class DesktopTray extends Context.Service<
  DesktopTray,
  {
    /** Shows the icon when running in the background is on, and removes it when it is off. */
    readonly sync: Effect.Effect<void>;
  }
>()("@ortres/desktop/window/DesktopTray") {}

const { logWarning } = makeComponentLogger("desktop-tray");

class TrayCreateError extends Schema.TaggedError<TrayCreateError>()("TrayCreateError", {
  cause: Schema.Defect(),
}) {}

/** @public */
export const make = Effect.gen(function* () {
  const environment = yield* DesktopEnvironment.DesktopEnvironment;
  const assets = yield* DesktopAssets.DesktopAssets;
  const appSettings = yield* DesktopAppSettings.DesktopAppSettings;
  const desktopWindow = yield* DesktopWindow.DesktopWindow;
  const electronApp = yield* ElectronApp.ElectronApp;
  const desktopState = yield* DesktopState.DesktopState;
  const runFork = Effect.runForkWith(yield* Effect.context<never>());
  const iconPaths = yield* assets.iconPaths;
  const icon = environment.platform === "win32" ? iconPaths.ico : iconPaths.png;
  let tray: Electron.Tray | null = null;

  const open = desktopWindow.activate.pipe(
    Effect.catchCause((cause) => logWarning("failed to open the window from the tray", { cause })),
  );
  const menu = () =>
    Electron.Menu.buildFromTemplate([
      {
        label: m(msg("Open {app}"), { app: environment.displayName }),
        click: () => runFork(open),
      },
      { type: "separator" },
      {
        label: m(msg("Quit {app}"), { app: environment.displayName }),
        click: () => runFork(electronApp.quit),
      },
    ]);

  const remove = () => {
    tray?.destroy();
    tray = null;
  };
  const create = (iconPath: string) =>
    Effect.try({
      try: () => {
        const created = new Electron.Tray(iconPath);
        created.setToolTip(environment.displayName);
        created.setContextMenu(menu());
        created.on("click", () => runFork(open));
        return created;
      },
      catch: (cause) => new TrayCreateError({ cause }),
    }).pipe(
      Effect.asSome,
      Effect.catch((cause) =>
        logWarning("failed to show the tray icon", { cause }).pipe(Effect.as(Option.none())),
      ),
    );
  yield* Effect.addFinalizer(() => Effect.sync(remove));
  const stopLocaleListener = onLocaleChange(() => tray?.setContextMenu(menu()));
  yield* Effect.addFinalizer(() => Effect.sync(stopLocaleListener));

  const sync = Effect.gen(function* () {
    if (environment.platform === "darwin" || Option.isNone(icon)) return;
    const wanted = (yield* appSettings.get).keepRunningInBackground;
    if (!wanted) {
      remove();
      return;
    }
    if (tray === null) tray = Option.getOrNull(yield* create(icon.value));
  }).pipe(
    Effect.ensuring(Effect.suspend(() => Ref.set(desktopState.trayShown, tray !== null))),
    Effect.withSpan("desktop.tray.sync"),
  );

  return DesktopTray.of({ sync });
});

export const layer = Layer.effect(DesktopTray, make);
