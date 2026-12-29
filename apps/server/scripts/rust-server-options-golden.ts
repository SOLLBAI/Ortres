// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records which options the real server resolves, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as NetService from "@ortres/shared/Net";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Command from "effect/cli/Command";
import * as GlobalFlag from "effect/cli/GlobalFlag";

import { isMtlsEnabled } from "../src/auth/MtlsServer.ts";
import { resolveServerConfig, sharedServerCommandFlags } from "../src/cli/config.ts";
import type * as ServerConfig from "../src/config.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-server-options-golden.ts <output.json>");
const output = NodePath.resolve(target);

interface Case {
  readonly args: ReadonlyArray<string>;
  readonly env?: Readonly<Record<string, string>>;
  /** The line behind `--bootstrap-fd`; `{fd}` in `args` and `env` stands for its number. */
  readonly envelope?: string;
}

const home = ["--base-dir", "home"];
const desktop = {
  mode: "desktop",
  noBrowser: true,
  port: 4001,
  t3Home: "desktop-home",
  host: "127.0.0.1",
  desktopBootstrapToken: "made-up-token",
  tailscaleServeEnabled: false,
  tailscaleServePort: 443,
};
const sent = (change: Readonly<Record<string, unknown>>) =>
  JSON.stringify({ ...desktop, ...change });

const numbers = [
  "1",
  "65535",
  "0",
  "65536",
  "-1",
  "x",
  "",
  " 80 ",
  "80.5",
  "80.0",
  "80.",
  ".8e2",
  "1e3",
  "0x50",
  "+80",
  "080",
];
const words = ["true", "yes", "on", "1", "y", "false", "no", "off", "0", "n", "TRUE", "maybe", ""];

const certificates = ["--tls-cert", "cert.pem", "--tls-key", "~/key.pem", "--tls-ca", "ca.pem"];

const levelNames = ["all", "trace", "debug", "info", "warn", "warning", "error", "fatal", "none"];
const levels = [
  ...levelNames,
  ...levelNames.map((name) => `${name.charAt(0).toUpperCase()}${name.slice(1)}`),
  "DEBUG",
  "loud",
  " debug ",
];

const cases: ReadonlyArray<Case> = [
  { args: home },
  { args: ["--base-dir=home"] },
  { args: ["--base-dir", "  home  "] },
  { args: ["--base-dir", "  "], env: { ORTRES_HOME: "env-home" } },
  { args: [], env: { ORTRES_HOME: "env-home" } },
  { args: home, env: { ORTRES_HOME: "env-home" } },
  { args: ["--base-dir", "~/home"] },
  { args: ["--base-dir", "home/../other"] },
  { args: ["--base-dir"] },
  { args: ["--base-dir", "a", "--base-dir", "b"] },
  { args: [...home, "--unknown"] },
  { args: [...home, "work"] },
  { args: ["work", ...home] },
  { args: [...home, " work "] },
  { args: [...home, "work", "more"] },
  { args: [...home, "--", "work"] },
  { args: [...home, "--host", "0.0.0.0"] },
  { args: [...home, "--host=::1"] },
  { args: [...home, "--host", "127.0.0.1"], env: { ORTRES_HOST: "0.0.0.0" } },
  { args: home, env: { ORTRES_HOST: "192.168.1.5" } },
  { args: home, env: { ORTRES_HOST: "" } },
  { args: [...home, "--host", "--lan"] },
  { args: [...home, "--host", "127.0.0.1", "--lan"] },
  { args: [...home, "--lan"] },
  { args: [...home, "--no-lan"] },
  { args: [...home, "--no-lan"], env: { ORTRES_LAN: "true" } },
  { args: [...home, "--no-lan=true"] },
  { args: [...home, "--no-lan", "true"] },
  { args: [...home, "--lan", "work"] },
  { args: [...home, "--lan", "--no-lan"] },
  { args: [...home, "--mode", "desktop"] },
  { args: [...home, "--mode", "web"], env: { ORTRES_MODE: "desktop" } },
  { args: [...home, "--mode", "phone"] },
  { args: [...home, "--mode", "desktop", "--lan"] },
  { args: home, env: { ORTRES_MODE: "desktop" } },
  { args: home, env: { ORTRES_MODE: "phone" } },
  { args: [...home, "--no-browser"] },
  { args: [...home, "--port", "4000"], env: { ORTRES_PORT: "5000" } },
  ...words.flatMap((word): ReadonlyArray<Case> => [
    { args: [...home, `--lan=${word}`] },
    { args: [...home, "--lan", word] },
    { args: home, env: { ORTRES_LAN: word } },
  ]),
  ...numbers.flatMap((number): ReadonlyArray<Case> => [
    { args: [...home, "--port", number] },
    { args: [...home, `--port=${number}`] },
    { args: home, env: { ORTRES_PORT: number } },
  ]),
  { args: [...home, "--mtls"] },
  { args: [...home, "--mtls"], env: { ORTRES_MTLS: "false" } },
  { args: [...home, "--no-mtls"], env: { ORTRES_MTLS: "true" } },
  { args: home, env: { ORTRES_MTLS: "yes" } },
  { args: home, env: { ORTRES_MTLS: "maybe" } },
  { args: [...home, ...certificates] },
  { args: [...home, "--no-mtls", ...certificates] },
  { args: [...home, "--tls-cert", " cert.pem "], env: { ORTRES_TLS_CERT: "other.pem" } },
  { args: [...home, "--tls-cert", " "], env: { ORTRES_TLS_CERT: "other.pem" } },
  { args: [...home, "--tls-key"] },
  {
    args: home,
    env: { ORTRES_TLS_CERT: "cert.pem", ORTRES_TLS_KEY: "~/key.pem", ORTRES_TLS_CA: "ca.pem" },
  },
  { args: [...home, "--tailscale-serve"] },
  { args: [...home, "--tailscale-serve", "--tailscale-serve-port", "8443"] },
  { args: [...home, "--tailscale-serve-port", "8443"] },
  { args: [...home, "--tailscale-serve-port", "0"] },
  { args: [...home, "--tailscale-serve", "--tailscale-serve-port", "65536"] },
  { args: [...home, "--no-tailscale-serve"], env: { ORTRES_TAILSCALE_SERVE: "1" } },
  { args: home, env: { ORTRES_TAILSCALE_SERVE: "1", ORTRES_TAILSCALE_SERVE_PORT: "8443" } },
  { args: home, env: { ORTRES_TAILSCALE_SERVE: "maybe" } },
  { args: home, env: { ORTRES_TAILSCALE_SERVE_PORT: "70000" } },
  ...levels.flatMap((level): ReadonlyArray<Case> => [
    { args: [...home, "--log-level", level] },
    { args: home, env: { ORTRES_LOG_LEVEL: level } },
  ]),
  { args: [...home, "--log-level", "debug"], env: { ORTRES_LOG_LEVEL: "Error" } },
  { args: [...home, "--log-level", "debug"], env: { ORTRES_LOG_LEVEL: "loud" } },
  { args: [...home, "--log-level"] },
  { args: [...home, "--log-level", "debug", "--log-level", "info"] },
  { args: [...home, "--log-websocket-events"] },
  { args: [...home, "--log-ws-events", "work"] },
  { args: [...home, "--log-ws-events", "--log-websocket-events"] },
  { args: [...home, "--no-log-websocket-events"] },
  { args: [...home, "--no-log-ws-events"] },
  { args: [...home, "--log-ws-events=maybe"] },
  { args: home, env: { ORTRES_LOG_WS_EVENTS: "true" } },
  { args: home, env: { ORTRES_LOG_WS_EVENTS: "maybe" } },
  {
    args: [...home, "--bootstrap-fd", "{fd}"],
    envelope: sent({ tailscaleServeEnabled: true, tailscaleServePort: 8443 }),
  },
  {
    args: [...home, "--bootstrap-fd", "{fd}", "--no-tailscale-serve"],
    envelope: sent({ tailscaleServeEnabled: true }),
  },
  {
    args: [...home, "--bootstrap-fd", "{fd}", "--tailscale-serve-port", "10000"],
    envelope: sent({ tailscaleServeEnabled: true }),
  },
  { args: ["--bootstrap-fd", "{fd}"], envelope: sent({}) },
  { args: [], env: { ORTRES_BOOTSTRAP_FD: "{fd}" }, envelope: sent({}) },
  { args: [...home, "--bootstrap-fd", "{fd}"], envelope: sent({ host: "0.0.0.0" }) },
  { args: ["--bootstrap-fd", "{fd}"], env: { ORTRES_HOME: "env-home" }, envelope: sent({}) },
  {
    args: ["--bootstrap-fd", "{fd}", "--port", "4000", "--host", "::1", "--mode", "web"],
    envelope: sent({}),
  },
  { args: ["--bootstrap-fd", "{fd}", "--lan"], envelope: sent({}) },
  { args: ["--bootstrap-fd", "{fd}"], envelope: `${sent({})}\nignored` },
  { args: ["--bootstrap-fd", "{fd}"], envelope: sent({ later: "field", desktopAppUpdate: true }) },
  { args: [...home, "--bootstrap-fd", "{fd}"], envelope: sent({ t3Home: undefined }) },
  { args: [...home, "--bootstrap-fd", "{fd}"], envelope: "" },
  { args: [...home, "--bootstrap-fd", "{fd}"], envelope: "\n" },
  { args: [...home, "--bootstrap-fd", "{fd}"], envelope: "no JSON" },
  ...(
    [
      { mode: "web" },
      { port: 0 },
      { port: "4001" },
      { port: 80.5 },
      { host: null },
      { host: "" },
      { t3Home: null },
      { noBrowser: undefined },
      { desktopBootstrapToken: undefined },
      { desktopBootstrapSecret: null },
      { desktopReadinessSecret: 1 },
      { shellEnvironmentPrepared: "yes" },
      { tailscaleServeEnabled: undefined },
      { tailscaleServePort: 70000 },
      { desktopHostFd: 0 },
      { desktopHostControlFd: 5 },
      { desktopAppUpdate: 1 },
      { desktopBrowserFd: -1 },
      { desktopBrowserControlFd: 1.5 },
      { resourceMonitorPath: " " },
      { resourceMonitorPath: "monitor" },
    ] as ReadonlyArray<Readonly<Record<string, unknown>>>
  ).map((change): Case => ({
    args: [...home, "--bootstrap-fd", "{fd}"],
    envelope: sent(change),
  })),
];

const recorder = process.cwd();
process.chdir(goldenHome);
const here = process.cwd();
const userHome = NodePath.join(here, "user");
const relative = (path: string) => NodePath.relative(here, path).replaceAll("\\", "/");

/** Resolving makes the folders of the home, so each is checked before. */
const layerFiles = Layer.effect(
  FileSystem.FileSystem,
  Effect.map(FileSystem.FileSystem, (fs) =>
    FileSystem.FileSystem.of({
      ...fs,
      makeDirectory: Effect.fn("makeDirectory")(function* (
        ...[path, options]: Parameters<typeof fs.makeDirectory>
      ) {
        yield* fs.makeDirectory(requireGoldenPath(path), options);
      }),
    }),
  ),
).pipe(Layer.provideMerge(NodeServices.layer));

const file = (path: string | undefined) => (path === undefined ? null : relative(path));

const answer = (config: ServerConfig.ServerConfig["Service"], automatic: boolean) => ({
  mode: config.mode,
  baseDir: relative(config.baseDir),
  stateDir: relative(config.stateDir),
  cwd: relative(config.cwd),
  host: config.host ?? null,
  privateNetworkOnly: config.privateNetworkOnly === true,
  port: automatic ? null : config.port,
  mtls: isMtlsEnabled(config)
    ? {
        certPath: file(config.tlsCertPath),
        keyPath: file(config.tlsKeyPath),
        caPath: file(config.tlsCaPath),
      }
    : null,
  logLevel: config.logLevel,
  tailscaleServePort: config.tailscaleServeEnabled ? config.tailscaleServePort : null,
});

const record = async (entry: Case, index: number) => {
  const file = `envelope-${index}`;
  NodeFS.writeFileSync(file, entry.envelope ?? "");
  const fd = NodeFS.openSync(file, "r");
  const given = (value: string) => value.replace("{fd}", String(fd));
  let automatic = false;
  let resolved: ServerConfig.ServerConfig["Service"] | undefined;
  const command = Command.make("ortres", sharedServerCommandFlags).pipe(
    Command.withHandler((flags) =>
      GlobalFlag.LogLevel.pipe(
        Effect.flatMap((level) =>
          resolveServerConfig(flags, level, {
            selectAutomaticPort: (preferred) =>
              Effect.sync(() => {
                automatic = true;
                return preferred;
              }),
          }),
        ),
        Effect.map((config) => {
          resolved = config;
        }),
      ),
    ),
  );
  const env = Object.fromEntries(
    Object.entries(entry.env ?? {}).map(([name, value]) => [name, given(value)]),
  );
  const exit = await Effect.runPromiseExit(
    Command.runWith(command, { version: "0.0.0" })(entry.args.map(given)).pipe(
      Effect.provide(
        Layer.mergeAll(
          layerFiles,
          NetService.layer,
          Layer.succeed(HostProcess.HomeDirectory, userHome),
          ConfigProvider.layer(ConfigProvider.fromEnv({ env })),
        ),
      ),
    ),
  );
  if (resolved !== undefined && !resolved.baseDir.startsWith(here)) {
    throw new Error(`A case left the temporary folder: ${entry.args.join(" ")}`);
  }
  const ran = Exit.isSuccess(exit) && resolved !== undefined;
  return { ...entry, resolved: ran && resolved ? answer(resolved, automatic) : null };
};

try {
  const golden = [];
  for (const [index, entry] of cases.entries()) golden.push(await record(entry, index));
  NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
  NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
  console.error(`Recorded ${golden.length} cases.`);
} finally {
  process.chdir(recorder);
}
