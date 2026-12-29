// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off effectFnOpportunity:off - Records what the real Ortres Connect routes answer and store, for the Rust port. No relay is asked.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";

import * as NodePlatformCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { EnvironmentHttpApi, EnvironmentId } from "@ortres/contracts";
import {
  RELAY_HEALTH_REQUEST_TYP,
  RELAY_MINT_REQUEST_TYP,
  signRelayJwt,
} from "@ortres/shared/relayJwt";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import { HttpClient, HttpServer } from "effect/http";
import * as HttpApi from "effect/http-api/HttpApi";
import * as HttpApiBuilder from "effect/http-api/HttpApiBuilder";
import * as Etag from "effect/http/Etag";
import * as HttpPlatform from "effect/http/HttpPlatform";
import * as HttpRouter from "effect/http/HttpRouter";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as NetAddress from "effect/net/NetAddress";

import * as EnvironmentAuth from "../src/auth/EnvironmentAuth.ts";
import * as AuthHttp from "../src/auth/http.ts";
import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import * as CliTokenManager from "../src/cloud/CliTokenManager.ts";
import * as CloudLink from "../src/cloud/CloudLink.ts";
import * as ConnectReachability from "../src/cloud/ConnectReachability.ts";
import * as EnvironmentKeys from "../src/cloud/environmentKeys.ts";
import * as ConnectHttp from "../src/cloud/http.ts";
import * as ManagedEndpointRuntime from "../src/cloud/ManagedEndpointRuntime.ts";
import * as ServerConfig from "../src/config.ts";
import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as ServerHttp from "../src/http.ts";
import * as Sqlite from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as AgentAwarenessRelay from "../src/relay/AgentAwarenessRelay.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [out] = process.argv.slice(2);
if (out === undefined) throw new Error("Name the file to write.");

const NOW = 1_800_000_000_123;
const SECONDS = Math.floor(NOW / 1000);
Date.now = () => NOW;

const ENVIRONMENT_ID = "test-environment";
const DESCRIPTOR = {
  environmentId: EnvironmentId.make(ENVIRONMENT_ID),
  label: "Golden",
  platform: { os: "linux" as const, arch: "x64" as const },
  serverVersion: "0.0.0-test",
  capabilities: { repositoryIdentity: false },
};

/** A key of 32 equal bytes, which the port makes again from that byte. */
const keyOf = (byte: number) => {
  const prefix = Buffer.from("302e020100300506032b657004220420", "hex");
  const der = Buffer.concat([prefix, Buffer.alloc(32, byte)]);
  const key = NodeCrypto.createPrivateKey({ key: der, format: "der", type: "pkcs8" });
  return {
    privateKey: key.export({ format: "pem", type: "pkcs8" }) as string,
    publicKey: NodeCrypto.createPublicKey(key).export({
      format: "pem",
      type: "spki",
    }) as string,
  };
};
const ENVIRONMENT_KEY_BYTE = 7;
const environmentKeys = keyOf(ENVIRONMENT_KEY_BYTE);
const storedKeys = new TextEncoder().encode(JSON.stringify(environmentKeys));
const relayKeys = keyOf(9);
const otherKeys = keyOf(11);

const KEY_PAIR = "cloud-link-ed25519-key-pair";
/** Every secret of Connect that is stored now, but for the environment's own key. */
const stored = new Map<string, Uint8Array>();
const unreadable = new Set<string>();

/** The real store on real files. It only says what it stored, and can refuse to read a secret. */
const layerSecrets = Layer.effect(
  ServerSecretStore.ServerSecretStore,
  Effect.gen(function* () {
    const real = yield* ServerSecretStore.ServerSecretStore;
    yield* real.set(KEY_PAIR, storedKeys);
    const note = (name: string, value: Uint8Array) =>
      Effect.sync(() => {
        if (name.startsWith("cloud-") && name !== KEY_PAIR) stored.set(name, value);
      });
    return ServerSecretStore.ServerSecretStore.of({
      ...real,
      get: (name) =>
        // Asked at each read: Node builds some of its reads once.
        Effect.suspend(() =>
          unreadable.has(name)
            ? Effect.fail(
                new ServerSecretStore.SecretStoreReadError({
                  resource: `secret ${name}`,
                  cause: new Error("busy"),
                }),
              )
            : real.get(name),
        ),
      set: (name, value) => real.set(name, value).pipe(Effect.tap(() => note(name, value))),
      create: (name, value) => real.create(name, value).pipe(Effect.tap(() => note(name, value))),
      remove: (name) =>
        real.remove(name).pipe(Effect.tap(() => Effect.sync(() => stored.delete(name)))),
    });
  }),
).pipe(Layer.provide(ServerSecretStore.layer));

class Api extends HttpApi.make("environment").add(
  EnvironmentHttpApi.groups.auth,
  EnvironmentHttpApi.groups.connect,
) {}

type Live =
  | EnvironmentAuth.EnvironmentAuth
  | ServerSecretStore.ServerSecretStore
  | ServerSettings.ServerSettingsService;
let live = Context.empty() as Context.Context<Live>;

const layerRoutes = Layer.mergeAll(
  Layer.effectDiscard(
    Effect.context<Live>().pipe(
      Effect.tap((context) =>
        Effect.sync(() => {
          live = context;
        }),
      ),
    ),
  ),
  HttpApiBuilder.layer(Api).pipe(
    Layer.provide([AuthHttp.layer, ConnectHttp.layer]),
    Layer.provide(AuthHttp.layerAuthenticatedAuth),
    Layer.provide(ServerHttp.layerApiBodyLimit),
    Layer.provide(CloudLink.layer),
    Layer.provide(EnvironmentKeys.layer),
    Layer.provide(
      Layer.mock(ConnectReachability.ConnectReachability)({ latest: Effect.succeedNone }),
    ),
  ),
).pipe(
  Layer.provide(ServerHttp.layerBrowserApiCors),
  Layer.provide(EnvironmentAuth.layer.pipe(Layer.provideMerge(layerSecrets))),
  Layer.provide(ServerSettings.layerTest()),
  Layer.provide([
    ManagedPolicy.layerTest(),
    Sqlite.layerMemory,
    ServerEnvironment.layerIdentity,
    Layer.mock(ServerEnvironment.ServerEnvironment)({
      getEnvironmentId: Effect.succeed(DESCRIPTOR.environmentId),
      getDescriptor: Effect.succeed(DESCRIPTOR),
    }),
    Layer.mock(ManagedEndpointRuntime.CloudManagedEndpointRuntime)({
      withLinkStateLock: (effect) => effect,
      applyConfig: () => Effect.succeed({ status: "disabled" as const }),
      inspectConnector: Effect.succeed(null),
    }),
    Layer.mock(CliTokenManager.CloudCliTokenManager)({}),
    Layer.mock(AgentAwarenessRelay.AgentAwarenessRelay)({ requestCatchUp: () => Effect.void }),
    Layer.mock(HttpServer.HttpServer)({
      address: NetAddress.inetAddressFromIpStringUnsafe("127.0.0.1", 3773),
    }),
    Layer.succeed(
      HttpClient.HttpClient,
      HttpClient.make(() => Effect.die("No relay is asked here.")),
    ),
  ]),
  Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortres-connect-golden-" })),
  Layer.provideMerge(
    HttpPlatform.layer.pipe(
      Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodePlatformCrypto.layer)),
      Layer.provideMerge(Etag.layerWeak),
    ),
  ),
  // Refusals are logged on purpose here, and the log is no part of the recording.
  Layer.provide(Logger.layer([])),
);

const random = await Effect.runPromise(
  SecureRandom.SecureRandom.pipe(Effect.provide(SecureRandom.layerWebCrypto)),
);
const web = HttpRouter.toWebHandler(layerRoutes, { disableLogger: true });
const context = Context.make(SecureRandom.SecureRandom, random);
const run = <A, E>(effect: Effect.Effect<A, E, Live>) =>
  Effect.runPromise(Effect.provideContext(effect, live));

const asText = (secrets: ReadonlyMap<string, Uint8Array>) =>
  Object.fromEntries(
    [...secrets]
      .map(([name, value]) => [name, new TextDecoder().decode(value)] as const)
      .toSorted(([left], [right]) => (left < right ? -1 : 1)),
  );

const difference = (
  before: Readonly<Record<string, string>>,
  after: Readonly<Record<string, string>>,
) => ({
  ...Object.fromEntries(
    Object.keys(before).flatMap((name) => (name in after ? [] : [[name, null] as const])),
  ),
  ...Object.fromEntries(Object.entries(after).filter(([name, value]) => before[name] !== value)),
});

/** What differs in every run, wherever it is: in the body, or inside the proof of a reply. */
const masked = (value: any): any => {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(masked);
  return Object.fromEntries(
    Object.entries(value).map(([name, field]) => [
      name,
      name === "jti" || name === "credential" ? `{{${name}}}` : masked(field),
    ]),
  );
};
const opened = (proof: string) => {
  const [header, payload, signature] = proof.split(".");
  const isSigned = NodeCrypto.verify(
    null,
    Buffer.from(`${header}.${payload}`),
    environmentKeys.publicKey,
    Buffer.from(signature ?? "", "base64url"),
  );
  if (!isSigned) throw new Error("A reply is not signed by the environment.");
  const read = (part = "") => JSON.parse(Buffer.from(part, "base64url").toString("utf8"));
  return { header: read(header), payload: read(payload) };
};

const steps: Array<unknown> = [];
let bearer = "";

interface Change {
  /** Secrets to write, and to remove with null, before the request. */
  readonly secrets?: Readonly<Record<string, string | null>>;
  readonly unreadable?: ReadonlyArray<string>;
  readonly requireApproval?: boolean;
}

const step = async (
  name: string,
  method: "GET" | "POST",
  path: string,
  body: string,
  change: Change = {},
  contentType = "application/json",
) => {
  for (const [secret, value] of Object.entries(change.secrets ?? {})) {
    await run(
      Effect.flatMap(ServerSecretStore.ServerSecretStore, (secrets) =>
        value === null
          ? secrets.remove(secret)
          : secrets.set(secret, new TextEncoder().encode(value)),
      ),
    );
  }
  if (change.requireApproval !== undefined) {
    const requireConnectDeviceApproval = change.requireApproval;
    await run(
      Effect.flatMap(ServerSettings.ServerSettingsService, (settings) =>
        settings.updateSettings({ requireConnectDeviceApproval }),
      ),
    );
  }
  for (const secret of change.unreadable ?? []) unreadable.add(secret);
  const before = asText(stored);
  const response = await web.handler(
    new Request(`http://127.0.0.1:3773${path}`, {
      method,
      headers: {
        host: "127.0.0.1:3773",
        ...(method === "POST" ? { "content-type": contentType } : {}),
        ...(path.startsWith("/api/connect/") ? { authorization: `Bearer ${bearer}` } : {}),
      },
      ...(method === "POST" ? { body } : {}),
    }),
    context as never,
  );
  unreadable.clear();
  const text = await response.text();
  const isJson = response.headers.get("content-type")?.startsWith("application/json") === true;
  const answer = isJson ? JSON.parse(text) : text;
  steps.push({
    name,
    path,
    // The body of an oversized request is not worth keeping.
    sent: body.length > 100_000 ? null : body,
    ...change,
    status: response.status,
    noStore:
      response.headers.get("cache-control") === "no-store" &&
      response.headers.get("pragma") === "no-cache",
    // As text, so that the order of the fields counts.
    answer: isJson
      ? JSON.stringify(masked({ ...answer, ...(answer.proof ? { proof: "{{proof}}" } : {}) }))
      : text,
    ...(isJson && answer.proof ? { proof: JSON.stringify(masked(opened(answer.proof))) } : {}),
    // Null is a secret that is gone.
    wrote: difference(before, asText(stored)),
  });
};

const LINK = {
  "cloud-mint-ed25519-public-key": relayKeys.publicKey,
  "cloud-relay-url": "https://relay.example.test",
  "cloud-relay-issuer": " https://issuer.example.test// ",
  "cloud-linked-user-id": "cloud-user-1",
  "cloud-relay-environment-credential": "test-credential-1",
};

let count = 0;
const claims = (more: Readonly<Record<string, unknown>> = {}) => {
  count += 1;
  return {
    iss: "https://issuer.example.test",
    aud: `t3-env:${ENVIRONMENT_ID}`,
    sub: "cloud-user-1",
    jti: `../jti-${count}`,
    iat: SECONDS,
    exp: SECONDS + 60,
    environmentId: ENVIRONMENT_ID,
    nonce: `nonce-${count}`,
    ...more,
  };
};
const healthClaims = (more: Readonly<Record<string, unknown>> = {}) =>
  claims({ scope: ["environment:status"], ...more });
const mintClaims = (more: Readonly<Record<string, unknown>> = {}) =>
  claims({
    clientProofKeyThumbprint: "client-key",
    cnf: { jkt: "client-key" },
    scope: ["environment:connect"],
    ...more,
  });
const signed = (
  payload: Readonly<Record<string, unknown>>,
  typ: string,
  privateKey = relayKeys.privateKey,
) =>
  Effect.runPromise(
    signRelayJwt({ privateKey, typ, payload }).pipe(
      Effect.provide(NodePlatformCrypto.layerSignature),
    ),
  );
/** A token whose header the relay's own signer would not write. */
const signedAs = (header: unknown, payload: string) => {
  const encode = (text: string) => Buffer.from(text).toString("base64url");
  const input = `${encode(JSON.stringify(header))}.${encode(payload)}`;
  const signature = NodeCrypto.sign(null, Buffer.from(input), relayKeys.privateKey);
  return `${input}.${signature.toString("base64url")}`;
};
const HEALTH = "/api/t3-connect/health";
const MINT = "/api/t3-connect/mint-credential";
const send = (name: string, path: string, proof: string, change?: Change) =>
  step(name, "POST", path, JSON.stringify({ proof }), change);
const health = async (
  name: string,
  more?: Readonly<Record<string, unknown>>,
  change?: Change,
  typ = RELAY_HEALTH_REQUEST_TYP,
) => send(name, HEALTH, await signed(healthClaims(more), typ), change);
const mint = async (
  name: string,
  more?: Readonly<Record<string, unknown>>,
  change?: Change,
  typ = RELAY_MINT_REQUEST_TYP,
) => send(name, MINT, await signed(mintClaims(more), typ), change);

// The first request builds the layers that `run` then uses.
await web.handler(new Request("http://127.0.0.1:3773/api/auth/session"), context as never);

await health("health.no-public-key");
await health(
  "health.no-issuer",
  {},
  { secrets: { ...LINK, "cloud-relay-issuer": null, "cloud-relay-url": null } },
);
await health("health.no-account", {}, { secrets: { ...LINK, "cloud-linked-user-id": null } });
await mint("mint.no-account");
await health("health", {}, { secrets: LINK });
await mint("mint");
await health(
  "health.issuer-is-relay-url",
  { iss: "https://relay.example.test" },
  {
    secrets: { "cloud-relay-issuer": null },
  },
);
await health(
  "health.unreadable-key",
  {},
  {
    secrets: LINK,
    unreadable: ["cloud-mint-ed25519-public-key"],
  },
);
await mint("mint.unreadable-issuer", {}, { unreadable: ["cloud-relay-issuer"] });
await mint("mint.unreadable-account", {}, { unreadable: ["cloud-linked-user-id"] });

const once = await signed(healthClaims(), RELAY_HEALTH_REQUEST_TYP);
await send("health.once", HEALTH, once);
await send("health.replayed", HEALTH, once);
await health("health.jti-again", { jti: "same-jti" });
await health("health.jti-replayed", { jti: "same-jti" });
await health("health.nonce-again", { nonce: "same-nonce" });
await health("health.nonce-replayed", { nonce: " same-nonce " });
await mint("mint.names-of-health-are-its-own", { jti: "same-jti", nonce: "same-nonce" });
await mint("mint.replayed", { jti: "same-jti", nonce: "same-nonce" });

for (const [name, more] of Object.entries({
  "wrong-issuer": { iss: "https://relay.example.test" },
  "issuer-not-trimmed": { iss: "https://issuer.example.test " },
  "wrong-audience": { aud: "t3-env:other" },
  "audience-list": { aud: [`t3-env:${ENVIRONMENT_ID}`] },
  "wrong-account": { sub: "cloud-user-2" },
  "wrong-environment": { environmentId: "other" },
  "wrong-scope": { scope: ["environment:connect"] },
  "two-scopes": { scope: ["environment:status", "environment:status"] },
  "no-scope": { scope: [] },
  "scope-is-text": { scope: "environment:status" },
  "blank-jti": { jti: " " },
  "no-nonce": { nonce: undefined },
  "number-jti": { jti: 5 },
  "no-iat": { iat: undefined },
  "no-exp": { exp: undefined },
  "fraction-iat": { iat: SECONDS + 0.5 },
  "text-exp": { exp: `${SECONDS + 60}` },
  "just-expired": { iat: SECONDS - 120, exp: SECONDS - 60 },
  "just-before-expiry": { iat: SECONDS - 120, exp: SECONDS - 59 },
  "from-the-future": { iat: SECONDS + 61, exp: SECONDS + 90 },
  "just-from-the-future": { iat: SECONDS + 60, exp: SECONDS + 90 },
  "too-long": { exp: SECONDS + 301 },
  "just-long-enough": { exp: SECONDS + 300 },
  "no-lifetime": { exp: SECONDS },
  "too-old": { iat: SECONDS - 361, exp: SECONDS - 61 },
  "just-too-old": { iat: SECONDS - 361, exp: SECONDS - 59 },
  "not-yet": { nbf: SECONDS + 61 },
  "just-yet": { nbf: SECONDS + 60 },
  "text-nbf": { nbf: "0" },
  "more-claims": { more: true, sub: " cloud-user-1 " },
})) {
  await health(`health.${name}`, more);
}
await health("health.mint-type", {}, {}, RELAY_MINT_REQUEST_TYP);
await health("health.type-of-any-case", {}, {}, "application/T3-Cloud-Health+JWT");
await send(
  "health.other-key",
  HEALTH,
  await signed(healthClaims(), RELAY_HEALTH_REQUEST_TYP, otherKeys.privateKey),
);
const header = { alg: "EdDSA", typ: RELAY_HEALTH_REQUEST_TYP };
const payload = () => JSON.stringify(healthClaims());
await send("health.header-key-id", HEALTH, signedAs({ ...header, kid: "a" }, payload()));
await send("health.header-number-key-id", HEALTH, signedAs({ ...header, kid: 1 }, payload()));
await send("health.header-crit", HEALTH, signedAs({ ...header, crit: ["exp"] }, payload()));
await send("health.header-b64", HEALTH, signedAs({ ...header, b64: true }, payload()));
await send("health.header-alg", HEALTH, signedAs({ ...header, alg: "none" }, payload()));
await send("health.header-no-type", HEALTH, signedAs({ alg: "EdDSA" }, payload()));
await send("health.payload-is-a-list", HEALTH, signedAs(header, "[]"));
await send("health.payload-is-no-json", HEALTH, signedAs(header, "{"));
const whole = await signed(healthClaims(), RELAY_HEALTH_REQUEST_TYP);
await send("health.padded", HEALTH, `${whole}==`);
await send("health.four-parts", HEALTH, `${whole}.`);
await send("health.two-parts", HEALTH, whole.slice(0, whole.lastIndexOf(".")));
await send("health.no-signature", HEALTH, whole.slice(0, whole.lastIndexOf(".") + 1));
await send("health.spaces-around", HEALTH, ` ${whole}\n`);

for (const [name, more] of Object.entries({
  "other-confirmed-key": { cnf: { jkt: "other-key" } },
  "no-confirmed-key": { cnf: {} },
  "no-confirmation": { cnf: undefined },
  "no-client-key": { clientProofKeyThumbprint: undefined },
  "trimmed-client-key": {
    clientProofKeyThumbprint: " client-key-2 ",
    cnf: { jkt: "client-key-2" },
  },
  "named-device": { deviceId: "device-1" },
  "blank-device": { deviceId: " " },
  "null-device": { deviceId: null },
  "wrong-scope": { scope: ["environment:status"] },
})) {
  await mint(`mint.${name}`, more);
}
await mint("mint.health-type", {}, {}, RELAY_HEALTH_REQUEST_TYP);
await mint("mint.with-approval", {}, { requireApproval: true });
await mint("mint.with-approval-again");
await mint("mint.without-approval", {}, { requireApproval: false });

const escaped = relayKeys.publicKey.trim().replaceAll("\n", "\\n");
const publicKey = (value: string) => ({ secrets: { "cloud-mint-ed25519-public-key": value } });
await health("health.escaped-key", {}, publicKey(escaped));
await health("health.byte-order-mark", {}, publicKey(`\u{feff}${relayKeys.publicKey}`));
await health("health.two-keys", {}, publicKey(relayKeys.publicKey + relayKeys.publicKey));
await health(
  "health.key-of-another-kind",
  {},
  publicKey(
    NodeCrypto.createPublicKey(
      NodeCrypto.createPrivateKey({
        key: Buffer.concat([
          Buffer.from("302e020100300506032b656e04220420", "hex"),
          Buffer.alloc(32, 9),
        ]),
        format: "der",
        type: "pkcs8",
      }),
    ).export({ format: "pem", type: "spki" }) as string,
  ),
);
await health("health.no-key", {}, publicKey("nothing"));

// The routes answer these before Connect is asked.
await step("route.no-proof", "POST", HEALTH, "{}", { secrets: LINK });
await step("route.blank-proof", "POST", HEALTH, '{"proof":" "}');
await step("route.no-json", "POST", MINT, "{");
await step("route.form", "POST", MINT, "proof=a", {}, "application/x-www-form-urlencoded");
await step("route.too-large", "POST", HEALTH, JSON.stringify({ proof: "a".repeat(1_100_000) }));

// The link itself. Nothing here has a tunnel, whose registration would ask the relay.
bearer = (
  await run(
    Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
      auth.issueSession({ scopes: ["relay:read", "relay:write", "relay:configure"] }),
    ),
  )
).token;
const STATE = "/api/connect/link-state";
const CONFIG = "/api/connect/relay-config";
const tunnel = { providerKind: "cloudflare_tunnel", connectorToken: "test-token", tunnelId: "t1" };
const config = {
  relayUrl: "https://relay.example.test",
  relayIssuer: "https://issuer.example.test",
  cloudUserId: "cloud-user-1",
  environmentCredential: "test-credential-1",
  cloudMintPublicKey: relayKeys.publicKey,
  endpointRuntime: null,
};
const link = (name: string, more: Readonly<Record<string, unknown>> = {}, change?: Change) =>
  step(name, "POST", CONFIG, JSON.stringify({ ...config, ...more }), change);
const state = (name: string, change?: Change) => step(name, "GET", STATE, "", change);
const cleared = Object.fromEntries([...stored.keys()].toSorted().map((name) => [name, null]));

await state("state.nothing", { secrets: cleared });
for (const [name, more] of Object.entries({
  "http-url": { relayUrl: "http://relay.example.test" },
  "url-with-path": { relayUrl: "https://relay.example.test/a" },
  "url-with-user": { relayUrl: "https://a@relay.example.test" },
  "url-with-query": { relayUrl: "https://relay.example.test/?a=1" },
  "url-with-hash": { relayUrl: "https://relay.example.test/#a" },
  "no-url": { relayUrl: "relay" },
  "bad-issuer": { relayIssuer: "http://issuer.example.test" },
  "blank-credential": { environmentCredential: " " },
  "blank-account": { cloudUserId: "\t" },
  "bad-key": { cloudMintPublicKey: "key" },
  "relay-runtime": { endpointRuntime: { ...tunnel, providerKind: "t3_relay" } },
  "manual-runtime": { endpointRuntime: { ...tunnel, providerKind: "manual" } },
  "unknown-runtime": { endpointRuntime: { ...tunnel, providerKind: "other" } },
  "no-runtime": { endpointRuntime: undefined },
  "null-issuer": { relayIssuer: null },
  "number-account": { cloudUserId: 1 },
})) {
  await link(`link.${name}`, more);
}
await step("unlink.after-refusals", "POST", "/api/connect/unlink", "");
await link("link");
await state("state.linked");
await link("link.again-without-issuer", {
  relayIssuer: undefined,
  relayUrl: " https://relay.example.test// ",
  cloudMintPublicKey: escaped,
});
await link("link.other-account", { cloudUserId: "cloud-user-2" });
await link("link.unreadable-account", {}, { unreadable: ["cloud-linked-user-id"] });
await state("state.unreadable", { unreadable: ["cloud-relay-url"] });
await state("state.preferences-and-tunnel", {
  secrets: {
    "cloud-publish-agent-activity": "true",
    "cloud-hold-webhooks-while-offline": "true",
    "cloud-endpoint-runtime-config": JSON.stringify(tunnel),
    "cloud-endpoint-confirmed-origin": "{}",
    "cloud-cli-desired-link": "managed",
    "cloud-link-revoked": "true",
  },
});
await link("link.revoked-same-account");
await link(
  "link.revoked-other-account",
  { cloudUserId: "cloud-user-2" },
  {
    secrets: { "cloud-link-revoked": "true" },
  },
);
await state("state.revoked-without-account", {
  secrets: { "cloud-link-revoked": "true", "cloud-linked-user-id": null },
});
await link("link.tunnel-with-nulls-is-refused", {
  endpointRuntime: { ...tunnel, providerKind: "manual", tunnelId: null },
});
// Registering the tunnel then asks the relay, which is not there: only what is stored counts here.
await link("link.tunnel", {
  endpointRuntime: { ...tunnel, connectorToken: " test-token ", tunnelId: null, tunnelName: "one" },
});
await state("state.tunnel");
await step("unlink", "POST", "/api/connect/unlink", "", {
  secrets: { ...LINK, "cloud-endpoint-runtime-config": "{}", "cloud-cli-desired-link": "managed" },
});
await state("state.unlinked");

// Who may ask what, and in which order a request is judged. Nothing is linked here.
const clientSteps: Array<unknown> = [];
const PROOF_REQUEST = {
  challenge: "challenge",
  relayIssuer: "https://relay.example.test",
  endpoint: {
    httpBaseUrl: "https://a.example.test",
    wsBaseUrl: "wss://a.example.test",
    providerKind: "cloudflare_tunnel",
  },
  origin: { localHttpHost: "127.0.0.1", localHttpPort: 3773 },
};
const clientRequests: ReadonlyArray<readonly ["GET" | "POST", string, unknown]> = [
  ["POST", "/api/connect/link-proof", PROOF_REQUEST],
  ["POST", CONFIG, { ...config, relayUrl: "relay" }],
  ["GET", STATE, null],
  ["POST", "/api/connect/unlink", null],
  ["POST", "/api/connect/preferences", { publishAgentActivity: true }],
  ["POST", "/api/connect/live-activity-preference", { liveActivitiesEnabled: true }],
];
for (const scopes of [
  null,
  ["orchestration:read"],
  ["relay:read"],
  ["relay:write"],
  ["relay:read", "relay:configure"],
  ["relay:read", "relay:write", "relay:configure"],
] as const) {
  const token =
    scopes === null
      ? null
      : (
          await run(
            Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
              auth.issueSession({ scopes }),
            ),
          )
        ).token;
  for (const [method, path, payload] of clientRequests) {
    for (const body of payload === null ? [""] : [JSON.stringify(payload), "{}"]) {
      const response = await web.handler(
        new Request(`http://127.0.0.1:3773${path}`, {
          method,
          headers: {
            host: "127.0.0.1:3773",
            ...(method === "POST" ? { "content-type": "application/json" } : {}),
            ...(token === null ? {} : { authorization: `Bearer ${token}` }),
          },
          ...(method === "POST" ? { body } : {}),
        }),
        context as never,
      );
      const text = await response.text();
      const answer = text.startsWith("{") ? JSON.parse(text) : text;
      clientSteps.push({
        scopes,
        method,
        path,
        sent: body,
        status: response.status,
        noStore:
          response.headers.get("cache-control") === "no-store" &&
          response.headers.get("pragma") === "no-cache",
        // `connect/relay.json` has the proof, and the id differs in every run.
        answer:
          response.status === 200 && path.endsWith("link-proof")
            ? null
            : answer.traceId
              ? { ...answer, traceId: "{{traceId}}" }
              : answer,
      });
    }
  }
}

NodeFS.writeFileSync(
  out,
  `${JSON.stringify(
    {
      now: NOW,
      environmentId: ENVIRONMENT_ID,
      environmentKeyByte: ENVIRONMENT_KEY_BYTE,
      descriptor: DESCRIPTOR,
      steps,
      clientSteps,
    },
    null,
    2,
  )}\n`,
);
await web.dispose();
console.log(`${steps.length} steps`);
process.exit(0);
