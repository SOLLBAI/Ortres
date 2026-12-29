// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what this server answers about themes and tells of its clients, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { AuthSessionId } from "@ortres/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as PairingGrantStore from "../src/auth/PairingGrantStore.ts";
import * as SessionStore from "../src/auth/SessionStore.ts";
import * as ServerConfig from "../src/config.ts";
import * as EnvironmentTheme from "../src/environmentTheme.ts";
import * as OrtresdAuthAccessFeed from "../src/ortresd/OrtresdAuthAccessFeed.ts";
import * as OrtresdThemes from "../src/ortresd/OrtresdThemes.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-server-answers-golden.ts <output.json>");
}
const output = NodePath.resolve(target);

const theme = { name: "Mine", appearance: "dark", canvas: "#101010", accent: "#7aa2f7" };
const choices: ReadonlyArray<unknown> = [
  null,
  {},
  { theme },
  { appearance: "dim" },
  { appearance: null },
  { themeId: "No!" },
  { themeId: "dark" },
  { themeId: "mine", theme: { ...theme, canvas: "red" } },
  { themeId: "mine", appearance: "dim" },
  { themeId: "mine", theme: null },
  { themeId: "gone" },
  { themeId: "mine", theme, appearance: "dark" },
  { themeId: "mine" },
  { themeId: "mine", theme: { name: "No colors", appearance: "light" } },
  { themeId: "mine", theme: { ...theme, css: '@import "https://example.com/a.css";' } },
  { themeId: "t3-code", theme },
  {
    themeId: "other",
    theme: {
      css: "a{}",
      accent: "#fff",
      appearance: "light",
      canvas: "#000",
      name: " Other ",
      x: 1,
    },
  },
  // What does not fit beside a valid appearance is left out.
  { themeId: "No!", appearance: "light" },
  { themeId: "mine", theme: { ...theme, canvas: "red" }, appearance: "system" },
  { theme, appearance: "light" },
  { themeId: "t3-code" },
  { themeId: "default" },
  { themeId: "mine", appearance: "system" },
];

const recordThemes = Effect.gen(function* () {
  const { environmentThemesDir } = yield* ServerConfig.ServerConfig;
  requireGoldenPath(environmentThemesDir);
  const settings = yield* ServerSettings.ServerSettingsService;
  const { environmentThemeApply } = yield* OrtresdThemes.makeHandlers;
  const steps: Array<unknown> = [];
  for (const choice of choices) {
    const answer = yield* environmentThemeApply(choice);
    const files = NodeFS.readdirSync(environmentThemesDir)
      .toSorted()
      .map((name) => [
        name,
        NodeFS.readFileSync(NodePath.join(environmentThemesDir, name), "utf8"),
      ]);
    const now = yield* settings.getSettings;
    steps.push({
      choice,
      answer,
      files: Object.fromEntries(files),
      settings: {
        defaultTheme: now.defaultTheme,
        themeIsSet: now.defaultThemeSetAt !== "",
        defaultAppearance: now.defaultAppearance,
        appearanceIsSet: now.defaultAppearanceSetAt !== "",
      },
    });
  }
  return steps;
}).pipe(
  Effect.provide(
    EnvironmentTheme.layer.pipe(
      Layer.provideMerge(ServerSettings.layerTest()),
      Layer.provideMerge(
        ServerConfig.layerTest(process.cwd(), NodePath.join(goldenHome, "themes-home")),
      ),
    ),
  ),
  Effect.scoped,
);

const at = DateTime.makeUnsafe("2027-01-15T07:00:00.000Z");
const later = DateTime.makeUnsafe("2027-01-15T07:05:00.250Z");
const session = (sessionId: string, connected: boolean) => ({
  sessionId: AuthSessionId.make(sessionId),
  subject: "owner",
  scopes: ["orchestration:read" as const, "settings:write" as const],
  method: "bearer-access-token" as const,
  client: { deviceType: "desktop" as const, label: "Laptop" },
  issuedAt: at,
  expiresAt: later,
  lastConnectedAt: connected ? at : null,
  connected,
  current: true,
});
const link = {
  id: "link-1",
  scopes: ["orchestration:read" as const, "settings:write" as const],
  subject: "one-time-token",
  createdAt: at,
  expiresAt: later,
};

const recordAccess = Effect.gen(function* () {
  const feed = yield* OrtresdAuthAccessFeed.make;
  return Array.from(yield* feed.pipe(Stream.take(8), Stream.runCollect));
}).pipe(
  Effect.provide(
    Layer.mergeAll(
      Layer.mock(PairingGrantStore.PairingGrantStore)({
        streamChanges: Stream.make(
          { type: "pairingLinkUpserted" as const, pairingLink: link },
          {
            type: "pairingLinkUpserted" as const,
            pairingLink: {
              ...link,
              label: "Phone",
              connectDeviceRequest: {
                verificationCode: "1234",
                client: { deviceType: "mobile" as const },
              },
            },
          },
          { type: "pairingLinkRemoved" as const, id: "link-1" },
          { type: "connectDevicesChanged" as const },
        ),
      }),
      Layer.mock(SessionStore.SessionStore)({
        cookieName: "test",
        legacyCookieName: undefined,
        streamChanges: Stream.make(
          { type: "clientUpserted" as const, clientSession: session("one", true) },
          { type: "clientUpserted" as const, clientSession: session("two", false) },
          { type: "clientRemoved" as const, sessionId: AuthSessionId.make("two") },
        ),
        listActive: () => Effect.succeed([session("one", true), session("two", false)]),
      }),
    ),
  ),
);

Effect.gen(function* () {
  const recorded = { themes: yield* recordThemes, access: yield* recordAccess };
  yield* Effect.sync(() => {
    NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
    NodeFS.writeFileSync(output, `${JSON.stringify(recorded, null, 1)}\n`);
    console.log(`${recorded.themes.length} themes, ${recorded.access.length} events`);
  });
}).pipe(Effect.provide(NodeServices.layer), NodeRuntime.runMain);
