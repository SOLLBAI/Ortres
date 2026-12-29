// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real server leaves around sign-in at its start, for ortresd without Node.
import "./rust-golden-home.ts";

import * as NodeFS from "node:fs";

import { DEFAULT_HOSTED_APP_URL } from "@ortres/shared/connectAuth";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Effect from "effect/Effect";

import { agentApprovalAppUrlConfig, hostedAppUrlConfig } from "../src/cloud/publicConfig.ts";
import { makePersistedServerRuntimeState } from "../src/serverRuntimeState.ts";
import { resolveLocalOrigin } from "../src/startupAccess.ts";

const [output] = process.argv.slice(2);
if (output === undefined) {
  throw new Error("Usage: rust-sign-in-without-node-golden.ts <output.json>");
}

const PORT = 3773;
const URLS = [
  undefined,
  "",
  " ",
  "https://app.example.test",
  " https://app.example.test/ ",
  "https://APP.example.test:443",
  "https://app.example.test:8443/",
  "https://user@app.example.test",
  "https://app.example.test?",
  "https://app.example.test#",
  "https://app.example.test?alias=true",
  "https://app.example.test/nested",
  "http://app.example.test",
  "http://localhost:5733",
  "http://127.0.0.1:5733/",
  "http://[::1]:5733",
  "http://127.0.0.2:5733",
  "ftp://localhost",
  "app.example.test",
];
const HOSTS = [
  { host: undefined, privateNetworkOnly: false },
  { host: "127.0.0.1", privateNetworkOnly: false },
  { host: "localhost", privateNetworkOnly: false },
  { host: "0.0.0.0", privateNetworkOnly: true },
  { host: "::", privateNetworkOnly: false },
  { host: "::1", privateNetworkOnly: false },
  { host: "192.168.1.20", privateNetworkOnly: false },
];

/** With the default of OrtresdAuth.ts for what the server refuses. */
const hostedApps = (given: string | undefined) =>
  Effect.all({
    app: hostedAppUrlConfig.pipe(Effect.orElseSucceed(() => DEFAULT_HOSTED_APP_URL)),
    agentApproval: agentApprovalAppUrlConfig.pipe(
      Effect.orElseSucceed(() => DEFAULT_HOSTED_APP_URL),
    ),
  }).pipe(
    Effect.provide(
      ConfigProvider.layer(
        ConfigProvider.fromEnv({
          env: given === undefined ? {} : { ORTRES_HOSTED_APP_URL: given },
        }),
      ),
    ),
    Effect.map((apps) => ({ given: given ?? null, ...apps })),
  );

const runtimeState = ({ host, privateNetworkOnly }: (typeof HOSTS)[number]) =>
  makePersistedServerRuntimeState({
    config: {
      host,
      privateNetworkOnly,
      devUrl: undefined,
      mtlsEnabled: false,
      tlsCertPath: undefined,
      tlsKeyPath: undefined,
      tlsCaPath: undefined,
    },
    port: PORT,
    serviceManaged: false,
    managedPolicy: null,
  }).pipe(
    Effect.map((state) => ({
      host: host ?? null,
      privateNetworkOnly,
      pairingOrigin: resolveLocalOrigin(host, PORT),
      state: { ...state, pid: "masked", startedAt: "masked", serverVersion: "masked" },
    })),
  );

const recorded = await Effect.runPromise(
  Effect.all({
    hostedApps: Effect.forEach(URLS, hostedApps),
    runtimeStates: Effect.forEach(HOSTS, runtimeState),
  }),
);
NodeFS.writeFileSync(output, `${JSON.stringify(recorded, null, 2)}\n`);
console.log(`Recorded ${URLS.length + HOSTS.length} cases`);
