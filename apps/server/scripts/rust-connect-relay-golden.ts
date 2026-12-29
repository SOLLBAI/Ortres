// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off effectFnOpportunity:off globalJsonInEffect:off unsafeEffectTypeAssertion:off anyUnknownInErrorContext:off - Records what the real Ortres Connect link asks a made-up relay and stores, for the Rust port. No request leaves this process.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";

import * as NodePlatformCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { EnvironmentId, formatConnectReachable } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import { HttpClient, HttpClientResponse, HttpServer } from "effect/http";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as NetAddress from "effect/net/NetAddress";
import * as Option from "effect/Option";
import * as Result from "effect/Result";

import * as EnvironmentAuth from "../src/auth/EnvironmentAuth.ts";
import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import * as CliTokenManager from "../src/cloud/CliTokenManager.ts";
import * as CloudLink from "../src/cloud/CloudLink.ts";
import * as ConnectReachability from "../src/cloud/ConnectReachability.ts";
import * as EnvironmentKeys from "../src/cloud/environmentKeys.ts";
import * as ManagedEndpointRuntime from "../src/cloud/ManagedEndpointRuntime.ts";
import * as ServerConfig from "../src/config.ts";
import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as AgentAwarenessRelay from "../src/relay/AgentAwarenessRelay.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [out] = process.argv.slice(2);
if (out === undefined) throw new Error("Name the file to write.");

const NOW = 1_800_000_000_123;
Date.now = () => NOW;
const RELAY = "https://relay.example.test";
process.env.ORTRES_RELAY_URL = RELAY;

const ENVIRONMENT_ID = "test environment/1";
const DESCRIPTOR = {
  environmentId: EnvironmentId.make(ENVIRONMENT_ID),
  label: "Golden",
  platform: { os: "linux" as const, arch: "x64" as const },
  serverVersion: "0.0.0-test",
  capabilities: { repositoryIdentity: false },
};
const ORIGIN = "http://127.0.0.1:3773";

/** A key of 32 equal bytes, which the port makes again from that byte. */
const keyOf = (byte: number) => {
  const prefix = Buffer.from("302e020100300506032b657004220420", "hex");
  const der = Buffer.concat([prefix, Buffer.alloc(32, byte)]);
  const key = NodeCrypto.createPrivateKey({ key: der, format: "der", type: "pkcs8" });
  return {
    privateKey: key.export({ format: "pem", type: "pkcs8" }) as string,
    publicKey: NodeCrypto.createPublicKey(key).export({ format: "pem", type: "spki" }) as string,
  };
};
const ENVIRONMENT_KEY_BYTE = 7;
const environmentKeys = keyOf(ENVIRONMENT_KEY_BYTE);
const relayKeys = keyOf(9);

const KEY_PAIR = "cloud-link-ed25519-key-pair";
let stored = new Map<string, string>();
/** The secret whose write fails. */
let unwritable: string | undefined;

interface Reply {
  readonly status: number;
  readonly headers?: Readonly<Record<string, string>>;
  readonly body: unknown;
}
let replies: Array<Reply> = [];
let asked: Array<unknown> = [];
let tunnels: Array<unknown> = [];
let recoveries: Array<unknown> = [];
let runtimeFailure: string | undefined;
let catchUps = 0;

const masked = (value: any): any => {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(masked);
  return Object.fromEntries(
    Object.entries(value).map(([name, field]) => [
      name,
      name === "jti" ? "{{jti}}" : masked(field),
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
  if (!isSigned) throw new Error("A proof is not signed by the environment.");
  const read = (part = "") => JSON.parse(Buffer.from(part, "base64url").toString("utf8"));
  return masked({ header: read(header), payload: read(payload) });
};

const layerMemorySecrets = Layer.mock(ServerSecretStore.ServerSecretStore)({
  get: (name) =>
    Effect.sync(() =>
      name === KEY_PAIR
        ? Option.some(new TextEncoder().encode(JSON.stringify(environmentKeys)))
        : Option.map(Option.fromUndefinedOr(stored.get(name)), (text) =>
            new TextEncoder().encode(text),
          ),
    ),
  set: (name, value) =>
    Effect.suspend(() => {
      if (name === unwritable) {
        return Effect.fail(
          new ServerSecretStore.SecretStorePersistError({
            resource: `secret ${name}`,
            cause: new Error("busy"),
          }),
        );
      }
      stored.set(name, new TextDecoder().decode(value));
      return Effect.void;
    }),
  remove: (name) =>
    Effect.sync(() => {
      stored.delete(name);
    }),
});

const answer = (input: {
  readonly method: string;
  readonly url: string;
  readonly authorization: string | null | undefined;
  readonly contentType: string | null | undefined;
  readonly body: string | null;
}) => {
  const body = input.body === null ? null : JSON.parse(input.body);
  asked.push({
    ...input,
    // As text, so that the order of the fields counts.
    body:
      body === null ? null : JSON.stringify(body.proof ? { ...body, proof: "{{proof}}" } : body),
    proof: body?.proof ? JSON.stringify(opened(body.proof)) : null,
  });
  const reply = replies.shift();
  if (reply === undefined) throw new Error("The relay was asked once too often.");
  return new Response(typeof reply.body === "string" ? reply.body : JSON.stringify(reply.body), {
    status: reply.status,
    headers: { "content-type": "application/json", ...reply.headers },
  });
};

const relay = HttpClient.make((request) =>
  Effect.sync(() => {
    const { body } = request;
    const reply = answer({
      method: request.method,
      url: request.url,
      authorization: request.headers.authorization,
      contentType: body._tag === "Uint8Array" ? body.contentType : null,
      body: body._tag === "Uint8Array" ? new TextDecoder().decode(body.body) : null,
    });
    return HttpClientResponse.fromWeb(request, reply);
  }),
);
// Preferences are sent with a client of their own, which is built on fetch.
globalThis.fetch = async (input, init) => {
  const request = new Request(input, init);
  return answer({
    method: request.method,
    url: request.url,
    authorization: request.headers.get("authorization"),
    contentType: request.headers.get("content-type"),
    body: await request.text(),
  });
};

const layer = CloudLink.layer.pipe(
  Layer.provide(EnvironmentKeys.layer),
  Layer.provide([
    layerMemorySecrets,
    ManagedPolicy.layerTest(),
    Layer.mock(EnvironmentAuth.EnvironmentAuth)({}),
    Layer.mock(ConnectReachability.ConnectReachability)({ latest: Effect.succeedNone }),
    Layer.mock(ServerEnvironment.ServerEnvironment)({
      getEnvironmentId: Effect.succeed(DESCRIPTOR.environmentId),
      getDescriptor: Effect.succeed(DESCRIPTOR),
    }),
    Layer.mock(ManagedEndpointRuntime.CloudManagedEndpointRuntime)({
      withLinkStateLock: (effect) => effect,
      applyConfig: (config) =>
        Effect.sync(() => {
          tunnels.push(config);
          if (config === null) return { status: "disabled" as const };
          const { providerKind, tunnelId, tunnelName } = config;
          const ids = {
            ...(tunnelId === undefined ? {} : { tunnelId }),
            ...(tunnelName === undefined ? {} : { tunnelName }),
          };
          return runtimeFailure === undefined
            ? { status: "running" as const, providerKind, pid: 4242, ...ids }
            : {
                status: "failed" as const,
                providerKind,
                failure: "spawn-failed" as const,
                reason: runtimeFailure,
                ...ids,
              };
        }) as never,
      requestRecovery: (config) =>
        Effect.sync(() => {
          recoveries.push(config);
        }) as never,
      inspectConnector: Effect.succeed(null),
    }),
    Layer.mock(CliTokenManager.CloudCliTokenManager)({
      getExisting: Effect.sync(() =>
        stored.has("cloud-cli-oauth-token")
          ? Option.some({ accessToken: "test-cli-token" } as never)
          : Option.none(),
      ),
    }),
    Layer.mock(AgentAwarenessRelay.AgentAwarenessRelay)({
      requestCatchUp: () =>
        Effect.sync(() => {
          catchUps += 1;
        }),
    }),
    Layer.mock(HttpServer.HttpServer)({
      address: NetAddress.inetAddressFromIpStringUnsafe("127.0.0.1", 3773),
    }),
    Layer.succeed(HttpClient.HttpClient, relay),
  ]),
  Layer.provide(ServerSettings.layerTest()),
  Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortres-connect-golden-" })),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodePlatformCrypto.layer)),
  Layer.provideMerge(SecureRandom.layerWebCrypto),
  Layer.provide(Logger.layer([])),
);

const cases: Array<unknown> = [];
await Effect.runPromise(
  Effect.scoped(
    Effect.gen(function* () {
      const context = yield* Layer.build(layer);
      const link = Context.get(context, CloudLink.CloudLink);
      const calls = {
        linkProof: (input: any) => link.linkProof(input),
        relayConfig: (input: any) => link.applyRelayConfig(input),
        unlink: () => link.unlink(),
        preferences: (input: any) => link.updatePreferences(input),
        liveActivity: (input: any) => link.updateLiveActivityPreference(input),
        reconcile: (input: any) => link.reconcileDesiredLinkIfStillDesired(input),
        register: (input: any) => link.registerManagedTunnelRecovery(input),
        recover: (input: any) => link.recoverManagedTunnel(input.origin, input.expected),
        startStored: (input: any) =>
          link.startManagedTunnelIfOriginConfirmed(input.origin, {
            requireConfirmedOrigin: input.needsConfirmedOrigin,
          }),
        release: () => link.releaseManagedTunnelOnShutdown(),
      } as const;

      const step = Effect.fn("step")(function* (
        name: string,
        call: keyof typeof calls,
        input: unknown,
        secrets: Readonly<Record<string, string>>,
        answers: ReadonlyArray<Reply> = [],
        more: { readonly runtimeFailure?: string; readonly unwritable?: string } = {},
      ) {
        stored = new Map(Object.entries(secrets));
        replies = [...answers];
        asked = [];
        tunnels = [];
        recoveries = [];
        catchUps = 0;
        runtimeFailure = more.runtimeFailure;
        unwritable = more.unwritable;
        const result = yield* Effect.result(
          (calls[call](input) as Effect.Effect<unknown, any>).pipe(
            Effect.provideContext(context as never),
          ) as Effect.Effect<unknown, any>,
        );
        if (replies.length > 0) throw new Error(`${name}: the relay was asked too seldom.`);
        const outcome = Result.isSuccess(result)
          ? { ok: call === "linkProof" ? opened(result.success as string) : result.success }
          : {
              error: {
                message: result.failure.message,
                rejection: result.failure.rejection ?? null,
                retryAfterMillis: result.failure.retryAfterMillis ?? null,
                runtimeStatus: result.failure.endpointRuntimeStatus ?? null,
                isRetryable: CloudLink.shouldRetryCloudLink(result.failure),
              },
            };
        cases.push({
          name,
          call,
          input: input ?? null,
          secrets,
          replies: answers,
          ...more,
          answer: outcome,
          asked,
          tunnels,
          recoveries,
          catchUps,
          stored: Object.fromEntries([...stored].toSorted(([a], [b]) => (a < b ? -1 : 1))),
        });
      });

      const tunnel = {
        providerKind: "cloudflare_tunnel",
        connectorToken: "test-token-1",
        tunnelId: "tunnel-1",
        tunnelName: "one",
      };
      const newTunnel = { ...tunnel, connectorToken: "test-token-2", tunnelId: "tunnel-2" };
      const LINK = {
        "cloud-mint-ed25519-public-key": relayKeys.publicKey,
        "cloud-relay-url": RELAY,
        "cloud-relay-issuer": "https://issuer.example.test/",
        "cloud-linked-user-id": "cloud-user-1",
        "cloud-relay-environment-credential": "test-credential-1",
      };
      const MANAGED = { ...LINK, "cloud-endpoint-runtime-config": JSON.stringify(tunnel) };
      const CONFIRMED = {
        ...MANAGED,
        "cloud-endpoint-confirmed-origin": JSON.stringify({
          config: tunnel,
          origin: { localHttpHost: "127.0.0.1", localHttpPort: 3773 },
        }),
      };
      const TOKEN = { "cloud-cli-oauth-token": "{}" };
      const WANTED = { ...TOKEN, "cloud-cli-desired-link": "managed" };
      const ok = (body: unknown): Reply => ({ status: 200, body });
      const ready = ok({ status: "ready" });
      const needsRecovery = ok({ status: "recovery_required" });
      const endpoint = {
        httpBaseUrl: "https://one.example.test",
        wsBaseUrl: "wss://one.example.test",
        providerKind: "cloudflare_tunnel",
      };
      const refusal = (
        status: number,
        _tag: string,
        code: string,
        more: Readonly<Record<string, unknown>> = {},
        headers: Readonly<Record<string, string>> = {},
      ): Reply => ({ status, headers, body: { _tag, code, traceId: "trace-1", ...more } });
      const unauthorized = refusal(401, "RelayAuthInvalidError", "auth_invalid", {
        reason: "invalid_bearer",
      });

      const proofRequest = {
        challenge: "challenge-1",
        relayIssuer: "https://issuer.example.test/",
        endpoint,
        origin: { localHttpHost: "10.0.0.1", localHttpPort: 1 },
      };
      const encode = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
      const challengeAt = (iat: unknown) => `${encode({ alg: "EdDSA" })}.${encode({ iat })}.eA`;
      yield* step("proof", "linkProof", proofRequest, {});
      for (const [name, iat] of Object.entries({
        "relay-clock": 1_700_000_000,
        fraction: 1.5,
        zero: 0,
        text: "1700000000",
      })) {
        yield* step(
          `proof.${name}`,
          "linkProof",
          { ...proofRequest, challenge: challengeAt(iat) },
          {},
        );
      }
      for (const providerKind of ["manual", "t3_relay"]) {
        yield* step(
          `proof.${providerKind}`,
          "linkProof",
          { ...proofRequest, endpoint: { ...endpoint, providerKind } },
          {},
        );
      }

      const config = {
        relayUrl: RELAY,
        relayIssuer: "https://issuer.example.test",
        cloudUserId: "cloud-user-1",
        environmentCredential: "test-credential-2",
        cloudMintPublicKey: relayKeys.publicKey,
        endpointRuntime: newTunnel,
      };
      yield* step("link", "relayConfig", config, {}, [ready]);
      yield* step("link.over-another-tunnel", "relayConfig", config, CONFIRMED, [ready]);
      yield* step("link.needs-recovery", "relayConfig", config, {}, [needsRecovery]);
      yield* step("link.revoked-at-once", "relayConfig", config, {}, [unauthorized]);
      const busy = refusal(503, "RelayInternalError", "internal_error", {
        reason: "database_unavailable",
      });
      yield* step("link.third-try", "relayConfig", config, {}, [busy, busy, ready]);
      yield* step("link.relay-stays-busy", "relayConfig", config, {}, [busy, busy, busy]);
      yield* step("link.connector-fails", "relayConfig", config, {}, [ready], {
        runtimeFailure: "no such file",
      });
      yield* step("link.no-tunnel", "relayConfig", { ...config, endpointRuntime: null }, CONFIRMED);
      yield* step("link.unwritable", "relayConfig", config, CONFIRMED, [], {
        unwritable: "cloud-relay-environment-credential",
      });
      yield* step("unlink", "unlink", undefined, { ...CONFIRMED, ...WANTED });

      yield* step("register", "register", ORIGIN, MANAGED, [ready]);
      yield* step(
        "register.clears-the-mark",
        "register",
        ORIGIN,
        {
          ...MANAGED,
          "cloud-link-revoked": "true",
        },
        [ready],
      );
      yield* step("register.not-linked", "register", ORIGIN, LINK);
      yield* step("register.no-credential", "register", ORIGIN, {
        "cloud-endpoint-runtime-config": JSON.stringify(tunnel),
      });
      yield* step("register.unreadable-config", "register", ORIGIN, {
        ...LINK,
        "cloud-endpoint-runtime-config": "{",
      });
      yield* step("register.no-tunnel-id", "register", ORIGIN, {
        ...LINK,
        "cloud-endpoint-runtime-config": JSON.stringify({ ...tunnel, tunnelId: undefined }),
      });
      yield* step("register.bad-origin", "register", "http://127.0.0.1:3773/a", MANAGED);
      yield* step("register.other-origin", "register", "https://10.0.0.1:443", MANAGED, [ready]);
      yield* step("register.revoked", "register", ORIGIN, MANAGED, [unauthorized]);

      const limit = { maxTunnels: 3 };
      const answers: Readonly<Record<string, Reply>> = {
        "key-mismatch": refusal(
          400,
          "RelayEnvironmentLinkProofInvalidError",
          "environment_link_proof_invalid",
          { reason: "environment_key_mismatch" },
        ),
        "proof-invalid": refusal(
          400,
          "RelayEnvironmentLinkProofInvalidError",
          "environment_link_proof_invalid",
          { reason: "replayed_nonce" },
        ),
        expired: refusal(
          401,
          "RelayEnvironmentLinkProofExpiredError",
          "environment_link_proof_expired",
          {},
          { "retry-after": "5" },
        ),
        limit: refusal(
          409,
          "RelayEnvironmentLinkLimitExceededError",
          "environment_link_limit_exceeded",
          limit,
        ),
        "wrong-code": refusal(409, "RelayEnvironmentLinkLimitExceededError", "other", limit),
        "not-authorized": refusal(
          403,
          "RelayEnvironmentConnectNotAuthorizedError",
          "environment_connect_not_authorized",
        ),
        "unknown-reason": refusal(403, "RelayAuthInvalidError", "auth_invalid", { reason: "new" }),
        unavailable: refusal(
          503,
          "RelayEnvironmentLinkUnavailableError",
          "environment_link_unavailable",
          { reason: "managed_endpoint_provisioning_failed", provisioningStage: "dns" },
          { "retry-after": "30" },
        ),
        "too-many": { status: 429, headers: { "retry-after": "86400" }, body: "slow down" },
        "retry-date": {
          status: 503,
          headers: { "retry-after": "Fri, 15 Jan 2027 08:01:30 GMT" },
          body: "",
        },
        "retry-nonsense": { status: 503, headers: { "retry-after": "soon" }, body: "" },
        "proxy-page": {
          status: 502,
          headers: { "cf-ray": "abc-123", "content-type": "text/html" },
          body: "<html>",
        },
        "odd-ray": { status: 404, headers: { "cf-ray": "a b" }, body: "" },
        redirect: { status: 302, headers: { location: "https://other.example.test" }, body: "" },
        "no-json": { status: 200, body: "{" },
        "other-shape": ok({ status: "later" }),
      };
      for (const [name, reply] of Object.entries(answers)) {
        yield* step(`refused.${name}`, "register", ORIGIN, MANAGED, [reply]);
      }

      const recovered = ok({ endpoint, endpointRuntime: newTunnel });
      yield* step("recover", "recover", { origin: ORIGIN }, CONFIRMED, [recovered]);
      yield* step("recover.expected", "recover", { origin: ORIGIN, expected: tunnel }, CONFIRMED, [
        recovered,
      ]);
      yield* step("recover.other", "recover", { origin: ORIGIN, expected: newTunnel }, CONFIRMED);
      yield* step("recover.not-linked", "recover", { origin: ORIGIN }, LINK);
      yield* step("recover.revoked", "recover", { origin: ORIGIN }, CONFIRMED, [unauthorized]);
      yield* step("recover.unsupported", "recover", { origin: ORIGIN }, CONFIRMED, [
        ok({ endpoint, endpointRuntime: { ...newTunnel, providerKind: "manual" } }),
      ]);
      yield* step("recover.no-endpoint", "recover", { origin: ORIGIN }, CONFIRMED, [
        ok({ endpointRuntime: newTunnel }),
      ]);

      const start = (needsConfirmedOrigin: boolean, origin = ORIGIN) => ({
        origin,
        needsConfirmedOrigin,
      });
      yield* step("start.confirmed", "startStored", start(true), CONFIRMED);
      yield* step("start.unconfirmed", "startStored", start(true), MANAGED);
      yield* step("start.anyway", "startStored", start(false), MANAGED);
      yield* step("start.other-port", "startStored", start(true, "http://127.0.0.1:1"), CONFIRMED);
      yield* step("start.fails", "startStored", start(true), CONFIRMED, [], {
        runtimeFailure: "no such file",
      });

      const challenge = ok({ challenge: "challenge-1", expiresAt: "2027-01-15T08:05:00.000Z" });
      const linked = (endpointRuntime: unknown, kind = "cloudflare_tunnel") =>
        ok({
          ok: true,
          environmentId: ENVIRONMENT_ID,
          endpoint: { ...endpoint, providerKind: kind },
          relayIssuer: "https://issuer.example.test",
          cloudUserId: "cloud-user-1",
          environmentCredential: "test-credential-2",
          cloudMintPublicKey: relayKeys.publicKey,
          endpointRuntime,
        });
      yield* step("reconcile", "reconcile", ORIGIN, WANTED, [challenge, linked(newTunnel)]);
      yield* step(
        "reconcile.publish-only",
        "reconcile",
        ORIGIN,
        {
          ...TOKEN,
          "cloud-cli-desired-link": "publish_only",
        },
        [challenge, linked(null, "manual")],
      );
      yield* step("reconcile.not-wanted", "reconcile", ORIGIN, TOKEN);
      yield* step("reconcile.signed-out", "reconcile", ORIGIN, {
        "cloud-cli-desired-link": "managed",
      });
      yield* step("reconcile.challenge-refused", "reconcile", ORIGIN, WANTED, [unauthorized]);
      yield* step("reconcile.link-refused", "reconcile", ORIGIN, WANTED, [
        challenge,
        answers.limit as Reply,
      ]);
      yield* step(
        "reconcile.other-account",
        "reconcile",
        ORIGIN,
        {
          ...CONFIRMED,
          ...WANTED,
          "cloud-linked-user-id": "cloud-user-2",
        },
        [challenge, linked(newTunnel)],
      );
      yield* step(
        "reconcile.revoked",
        "reconcile",
        ORIGIN,
        {
          ...CONFIRMED,
          ...WANTED,
          "cloud-link-revoked": "true",
        },
        [challenge, linked(newTunnel)],
      );

      const released = { ...CONFIRMED, ...WANTED };
      yield* step("release", "release", undefined, released, [ok({ ok: true })]);
      yield* step("release.still-provisioning", "release", undefined, released, [
        ok({ ok: false }),
      ]);
      yield* step("release.refused", "release", undefined, released, [unauthorized]);
      yield* step("release.not-wanted", "release", undefined, { ...CONFIRMED, ...TOKEN });
      yield* step("release.publish-only", "release", undefined, {
        ...released,
        "cloud-cli-desired-link": "publish_only",
      });
      yield* step("release.other-relay", "release", undefined, {
        ...released,
        "cloud-relay-url": "https://other.example.test",
      });
      yield* step("release.signed-out", "release", undefined, {
        ...CONFIRMED,
        "cloud-cli-desired-link": "managed",
      });

      const held = ok({ holdWebhooksWhileOffline: true });
      const both = { publishAgentActivity: true, holdWebhooksWhileOffline: true };
      yield* step("preferences", "preferences", both, LINK, [held]);
      yield* step("preferences.activity", "preferences", { publishAgentActivity: false }, LINK);
      yield* step("preferences.not-linked", "preferences", both, {});
      yield* step(
        "preferences.refused",
        "preferences",
        both,
        { ...LINK, "cloud-publish-agent-activity": "false" },
        [busy],
      );
      yield* step("preferences.unwritable-hold", "preferences", both, LINK, [held, held], {
        unwritable: "cloud-hold-webhooks-while-offline",
      });
      yield* step("live-activity", "liveActivity", true, LINK, [ok({ ok: true })]);
      yield* step("live-activity.not-linked", "liveActivity", true, {});
      yield* step("live-activity.revoked", "liveActivity", true, {
        ...LINK,
        "cloud-link-revoked": "true",
      });
      yield* step("live-activity.refused", "liveActivity", false, LINK, [unauthorized]);
    }),
  ).pipe(Effect.provide(Logger.layer([]))) as Effect.Effect<void>,
);

// Every diagnosis of a check, by what the check learned.
const checkedAt = "2027-01-15T08:00:00.123Z";
const reachability = [];
for (const readyConnections of [null, 0, 1, 4]) {
  const connector = {
    pid: 1,
    readyConnections,
    hostname: "one.example.test",
    origin: null,
    protocol: readyConnections === 1 ? null : "quic",
  };
  const endpoints: ReadonlyArray<ConnectReachability.EndpointProbe | null> = [
    null,
    { kind: "status", status: 200 },
    { kind: "status", status: 404 },
    { kind: "status", status: 502 },
    { kind: "status", status: 530 },
    { kind: "status", status: 530, cloudflareError: "1033" },
    { kind: "status", status: 530, cloudflareError: "1016" },
    { kind: "status", status: 530, cloudflareError: "1000" },
    { kind: "dns_failed" },
    { kind: "dns_failed", existsPublicly: true },
    { kind: "dns_failed", existsPublicly: false },
    { kind: "timeout" },
    { kind: "network_error" },
  ];
  for (const endpoint of endpoints) {
    for (const edgeReachable of [true, false]) {
      for (const exitNode of [null, { name: "box", online: true }]) {
        reachability.push({
          managedTunnelConfigured: true,
          connector,
          endpoint,
          edgeReachable,
          exitNode,
        });
      }
    }
  }
}
const nothing = { connector: null, endpoint: null, edgeReachable: null, exitNode: null };
reachability.push({ ...nothing, managedTunnelConfigured: false });
reachability.push({ ...nothing, managedTunnelConfigured: true });
reachability.push({
  managedTunnelConfigured: true,
  connector: { pid: 1, readyConnections: null, hostname: null, origin: null, protocol: null },
  endpoint: { kind: "timeout" as const },
  edgeReachable: true,
  exitNode: { name: null, online: true },
});
const diagnoses = reachability.map((facts) => {
  const result = ConnectReachability.classifyReachability(facts, checkedAt);
  const text =
    result.status === "reachable"
      ? formatConnectReachable(result)
      : ConnectReachability.formatReachabilityFailure(result);
  return { facts, answer: JSON.stringify(result), text };
});

NodeFS.writeFileSync(
  out,
  `${JSON.stringify(
    {
      now: NOW,
      environmentId: ENVIRONMENT_ID,
      environmentKeyByte: ENVIRONMENT_KEY_BYTE,
      descriptor: DESCRIPTOR,
      relayUrl: RELAY,
      ownOrigin: ORIGIN,
      cases,
      checkedAt,
      diagnoses,
    },
    null,
    2,
  )}\n`,
);
process.exit(0);
