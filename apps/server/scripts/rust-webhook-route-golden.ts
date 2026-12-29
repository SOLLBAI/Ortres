// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off globalTimers:off - Records what the real webhook route answers and stores over real HTTP, for ortresd without Node.
import "./rust-golden-home.ts";

import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";
import * as NodeZlib from "node:zlib";

import * as PlatformCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeHttpPlatform from "@effect/platform-node/NodeHttpPlatform";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { EnvironmentHttpApi, EnvironmentId, ThreadId } from "@ortres/contracts";
import { RELAY_HOOK_DELIVERY_TYP, signRelayJwt } from "@ortres/shared/relayJwt";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as HttpRouter from "effect/http/HttpRouter";
import * as HttpServer from "effect/http/HttpServer";
import * as HttpApi from "effect/http-api/HttpApi";
import * as HttpApiBuilder from "effect/http-api/HttpApiBuilder";
import * as SqlClient from "effect/sql/SqlClient";
import * as TestClock from "effect/testing/TestClock";

import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import {
  CLOUD_MINT_PUBLIC_KEY,
  RELAY_ISSUER_SECRET,
  RELAY_URL_SECRET,
} from "../src/cloud/config.ts";
import * as ServerConfig from "../src/config.ts";
import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as ServerHttp from "../src/http.ts";
import * as ThreadLaunchService from "../src/orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../src/orchestration-v2/ThreadManagementService.ts";
import * as SqlitePersistence from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as ManagedProjectFolders from "../src/project/ManagedProjectFolders.ts";
import * as RelayDeliveryProof from "../src/scheduledTasks/RelayDeliveryProof.ts";
import * as ScheduledTaskService from "../src/scheduledTasks/ScheduledTaskService.ts";
import * as WebhookRoute from "../src/scheduledTasks/webhookRoute.ts";
import * as Scheduler from "../src/scheduling/Scheduler.ts";
import * as SecretRequests from "../src/secrets/SecretRequests.ts";
import * as Workflows from "../src/workflows/Workflows.ts";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-webhook-route-golden.ts <output.json>");
}
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
type Body =
  | { readonly text: string }
  | { readonly hex: string }
  | { readonly repeat: string; readonly times: number };
interface Step {
  readonly name: string;
  /** Before the request: secrets to set, or to remove with null. */
  readonly secrets?: Readonly<Record<string, string | null>>;
  readonly passes?: number;
  readonly sql?: string;
  /** How often it is sent; the last answer is recorded. */
  readonly times?: number;
  readonly method?: string;
  readonly target: string;
  readonly headers?: ReadonlyArray<readonly [string, string]>;
  readonly body?: Body;
  readonly chunked?: boolean;
}

/** 2026-12-28T12:00:00.000Z. */
const START = 1_798_459_200_000;
const SECOND = 1_000;
const HOUR = 3_600 * SECOND;
const ENVIRONMENT = "environment-1";
const ISSUER = "https://relay.example.test";
const MAX_BODY = 1024 * 1024;
const NO_ENGINE = "Workflows need Node to run, and this server runs without it.";

/** Made up, and the same in every recording. */
const pair = (byte: number) => {
  const der = Buffer.concat([
    Buffer.from("302e020100300506032b657004220420", "hex"),
    Buffer.alloc(32, byte),
  ]);
  const key = NodeCrypto.createPrivateKey({ key: der, format: "der", type: "pkcs8" });
  return {
    privateKey: String(key.export({ format: "pem", type: "pkcs8" })),
    publicKey: String(NodeCrypto.createPublicKey(key).export({ format: "pem", type: "spki" })),
  };
};
const mint = pair(7);
const forged = pair(8);

const proof = (
  claims: Json = {},
  options: { readonly privateKey?: string; readonly typ?: string } = {},
) => {
  const now = START / SECOND;
  const payload: Json = {
    iss: ISSUER,
    aud: `t3-env:${ENVIRONMENT}`,
    sub: ENVIRONMENT,
    jti: "proof:relay-1",
    iat: now,
    exp: now + 25 * 3_600,
    environmentId: ENVIRONMENT,
    deliveryId: "relay-1",
    receivedAt: new Date(START).toISOString(),
    hookId: "plain",
    ...claims,
  };
  for (const [name, value] of Object.entries(payload)) {
    if (value === undefined) delete payload[name];
  }
  return Effect.runPromise(
    signRelayJwt({
      privateKey: options.privateKey ?? mint.privateKey,
      typ: options.typ ?? RELAY_HOOK_DELIVERY_TYP,
      payload,
    }).pipe(Effect.provide(PlatformCrypto.layerSignature)),
  );
};
/** The three headers of the relay. */
const relayed = (
  id: string,
  token: string,
  receivedAt = new Date(START).toISOString(),
): ReadonlyArray<readonly [string, string]> => [
  ["x-t3-relay-delivery-id", id],
  ["x-t3-relay-received-at", receivedAt],
  ["x-t3-relay-delivery", token],
];
const relayStep = async (
  name: string,
  id: string,
  claims: Json = {},
  options: Parameters<typeof proof>[1] = {},
  more: Partial<Step> = {},
): Promise<Step> => ({
  name: `relay: ${name}`,
  method: "POST",
  target: "/api/hooks/plain/tok-plain",
  headers: relayed(id, await proof({ deliveryId: id, ...claims }, options)),
  body: { text: `{"from":"${name}"}` },
  ...more,
});

const hmac = (body: Buffer | string) =>
  NodeCrypto.createHmac("sha256", "made-up-secret").update(body).digest("hex");
const post = (name: string, path: string, more: Partial<Step> = {}): Step => ({
  name,
  method: "POST",
  target: path,
  body: { text: '{"a":1}' },
  ...more,
});
const plain = "/api/hooks/plain/tok-plain";
const signed = "/api/hooks/signed/tok-signed";
const NOW = START / SECOND;
const later = new Date(START + 26 * HOUR).toISOString();

const steps: ReadonlyArray<Step> = await Promise.all([
  post("post", plain, { headers: [["Content-Type", "application/json"]] }),
  { name: "get", target: `${plain}?a=1&b=%20x&token=t` },
  post("put", plain, { method: "PUT" }),
  post("patch", plain, { method: "PATCH" }),
  { name: "head", method: "HEAD", target: plain },
  { name: "head of nothing", method: "HEAD", target: "/api/hooks/none/none" },
  post("delete", plain, { method: "DELETE" }),
  { name: "options", method: "OPTIONS", target: plain },
  post("wrong token", "/api/hooks/plain/tok-other"),
  post("unknown hook", "/api/hooks/none/tok-plain"),
  post("no token", "/api/hooks/plain"),
  post("no token but a slash", "/api/hooks/plain/"),
  post("one part more", `${plain}/extra`),
  post("slash at the end", `${plain}/`),
  post("two slashes at the end", `${plain}//`),
  post("double slashes", "//api//hooks//plain//tok-plain"),
  post("upper-case path", "/API/Hooks/plain/tok-plain"),
  post("upper-case token", "/api/hooks/plain/TOK-PLAIN"),
  post("escaped path", "/api/hook%73/pl%61in/tok%2Dplain"),
  post("escaped slash in the path", "/api%2Fhooks/plain/tok-plain"),
  post("escaped slash in the token", "/api/hooks/plain/tok%2Fplain"),
  post("escaped parts", "/api/hooks/a%2Fb%3Fc%25d%20%C3%A9/tok%2B%26"),
  post("escaped spaces around", "/api/hooks/%20plain%20/%09tok-plain%C2%A0"),
  post("blank hook", "/api/hooks/%20/tok-plain"),
  post("blank token", "/api/hooks/plain/%20"),
  post("bad escape", "/api/hooks/%E0/tok-plain"),
  post("cut escape", "/api/hooks/plain/tok%2"),
  post("semicolon", `${plain};x=1?y=2`),
  post("query without a value", `${plain}?`),
  post("two question marks", `${plain}?a?b`),
  post("token of 100", `/api/hooks/plain/${"t".repeat(100)}`),
  post("token of 101", `/api/hooks/plain/${"t".repeat(101)}`),
  post("headers", plain, {
    headers: [
      ["Cookie", "t3_session=made-up"],
      ["Set-Cookie", "a=1"],
      ["Set-Cookie", "b=2"],
      ["X-Many", "one"],
      ["x-many", "two"],
      ["User-Agent", "first"],
      ["user-agent", "second"],
      ["X-Latin", "caf\u00e9"],
      ["Authorization", "Bearer made-up"],
      ["Origin", "https://site.example"],
      ["Accept-Encoding", "gzip"],
    ],
  }),
  {
    name: "post without a body",
    method: "POST",
    target: plain,
    headers: [["Content-Length", "0"]],
  },
  post("body that is no text", plain, { body: { hex: "efbbbf7b2261223a22ff227d" } }),
  post("chunked", plain, { chunked: true }),
  post("largest body", plain, { body: { repeat: "a", times: MAX_BODY } }),
  post("one byte more", plain, { body: { repeat: "a", times: MAX_BODY + 1 } }),
  post("one byte more, chunked", plain, {
    body: { repeat: "a", times: MAX_BODY + 1 },
    chunked: true,
  }),
  post("one byte more for no hook", "/api/hooks/none/none", {
    body: { repeat: "a", times: MAX_BODY + 1 },
  }),
  post("signed", signed, { headers: [["X-Signature", `sha256=${hmac('{"a":1}')}`]] }),
  post("signed over bytes that are no text", signed, {
    body: { hex: "ff00fe" },
    headers: [["X-Signature", `sha256=${hmac(Buffer.from("ff00fe", "hex"))}`]],
  }),
  post("signature of another body", signed, {
    headers: [["X-Signature", `sha256=${hmac('{"a":2}')}`]],
  }),
  post("no signature", signed),
  post("task that is off", "/api/hooks/off/tok-off"),
  post("key sent once", "/api/hooks/once/tok-once", { headers: [["X-Key", "one"]] }),
  post("key sent again", "/api/hooks/once/tok-once", { headers: [["X-Key", "one"]] }),

  post("relay headers without a link", plain, { headers: relayed("relay-0", await proof()) }),
  relayStep(
    "first",
    "relay-1",
    {},
    {},
    {
      secrets: { [CLOUD_MINT_PUBLIC_KEY]: mint.publicKey, [RELAY_ISSUER_SECRET]: `${ISSUER}/` },
    },
  ),
  relayStep("repeated", "relay-1"),
  relayStep("wrong token", "relay-2", {}, {}, { target: "/api/hooks/plain/other" }),
  relayStep("after a wrong token", "relay-2"),
  relayStep("for another delivery", "relay-3", { deliveryId: "relay-other" }),
  relayStep("for another hook", "relay-4", { hookId: "signed" }),
  relayStep("for another environment", "relay-5", { environmentId: "environment-2" }),
  relayStep("for another audience", "relay-6", { aud: "t3-env:environment-2" }),
  relayStep("of a list of audiences", "relay-7", { aud: [`t3-env:${ENVIRONMENT}`] }),
  relayStep("of another issuer", "relay-8", { iss: "https://other.example" }),
  relayStep("of another key", "relay-9", {}, { privateKey: forged.privateKey }),
  relayStep("of another type", "relay-10", {}, { typ: "t3-cloud-mint+jwt" }),
  relayStep(
    "of the type in full",
    "relay-11",
    {},
    { typ: "application/T3-relay-hook-delivery+jwt" },
  ),
  relayStep("without an id", "relay-12", { jti: undefined }),
  relayStep("with a blank subject", "relay-13", { sub: " " }),
  relayStep("with spaces around its names", "relay-14", {
    deliveryId: " relay-14 ",
    environmentId: ` ${ENVIRONMENT}`,
    hookId: "plain\t",
  }),
  relayStep("without its time", "relay-15", { iat: undefined }),
  relayStep("with half a second", "relay-16", { iat: NOW - 0.5 }),
  relayStep("from soon", "relay-17", { iat: NOW + 60 }),
  relayStep("from later", "relay-18", { iat: NOW + 61 }),
  relayStep("just old enough", "relay-19", { iat: NOW - 25 * 3_600 - 60 }),
  relayStep("too old", "relay-20", { iat: NOW - 25 * 3_600 - 61 }),
  relayStep("just ended", "relay-21", { exp: NOW - 59 }),
  relayStep("ended", "relay-22", { exp: NOW - 60 }),
  relayStep("that begins soon", "relay-23", { nbf: NOW + 60 }),
  relayStep("that begins later", "relay-24", { nbf: NOW + 61 }),
  relayStep("that begins with a word", "relay-25", { nbf: "now" }),
  relayStep("with another receive time", "relay-26", { receivedAt: later }),
  relayStep(
    "received later than now",
    "relay-27",
    { receivedAt: later },
    {},
    {
      headers: relayed(
        "relay-27",
        await proof({ deliveryId: "relay-27", receivedAt: later }),
        later,
      ),
    },
  ),
  post("relay: no proof", plain, { headers: relayed("relay-28", "").slice(0, 2) }),
  post("relay: broken proof", plain, { headers: relayed("relay-29", "a.b.c") }),
  post("relay: proof with an equals sign", plain, {
    headers: relayed("relay-30", `${await proof({ deliveryId: "relay-30" })}=`),
  }),
  relayStep(
    "the key with escaped lines",
    "relay-31",
    {},
    {},
    {
      secrets: { [CLOUD_MINT_PUBLIC_KEY]: mint.publicKey.replaceAll("\n", "\\n") },
    },
  ),
  relayStep(
    "the address in place of the issuer",
    "relay-32",
    {},
    {},
    {
      secrets: { [RELAY_ISSUER_SECRET]: null, [RELAY_URL_SECRET]: ` ${ISSUER}// ` },
    },
  ),
  relayStep(
    "a key that is none",
    "relay-33",
    {},
    {},
    {
      secrets: { [CLOUD_MINT_PUBLIC_KEY]: "none" },
    },
  ),
  relayStep(
    "held and in time",
    "relay-34",
    { hookId: "aged" },
    {},
    {
      secrets: { [CLOUD_MINT_PUBLIC_KEY]: mint.publicKey },
      passes: HOUR,
      target: "/api/hooks/aged/tok-aged",
    },
  ),
  relayStep(
    "held too long",
    "relay-35",
    { hookId: "aged" },
    {},
    {
      passes: SECOND,
      target: "/api/hooks/aged/tok-aged",
    },
  ),
  relayStep("the first again, a day later", "relay-1", {}, {}, { passes: 23 * HOUR }),
  relayStep("the first again, its proof ended", "relay-1", {}, {}, { passes: 3 * HOUR }),

  post("workflow hook", "/api/hooks/wf-inbound.push/tok"),
  post("workflow hook, too large", "/api/hooks/wf-inbound.push/tok", {
    body: { repeat: "a", times: MAX_BODY + 1 },
  }),
  post("the 60th in a minute", "/api/hooks/flood/tok-flood", { times: 60 }),
  post("the 61st", "/api/hooks/flood/tok-flood"),
  post("the 62nd", "/api/hooks/flood/tok-flood"),
  post("a minute later", "/api/hooks/flood/tok-flood", { passes: 60 * SECOND }),
  post("a database that fails", plain, {
    sql: "ALTER TABLE scheduled_tasks RENAME TO scheduled_tasks_away",
  }),
]);

const tasks: ReadonlyArray<{ readonly id: string; readonly token: string; readonly more?: Json }> =
  [
    { id: "plain", token: "tok-plain" },
    { id: "a/b?c%d \u00e9", token: "tok+&" },
    {
      id: "signed",
      token: "tok-signed",
      more: {
        schedule: {
          signature: { header: "X-Signature", encoding: "hex", prefix: "sha256=" },
        },
        secret: "made-up-secret",
      },
    },
    { id: "off", token: "tok-off", more: { enabled: 0 } },
    {
      id: "once",
      token: "tok-once",
      more: { schedule: { dedupe: { replayKey: "{{headers.x-key}}" } } },
    },
    {
      id: "aged",
      token: "tok-aged",
      more: { schedule: { maxDeliveryAgeMinutes: 60 } },
    },
    { id: "flood", token: "tok-flood" },
  ];
const rows = tasks.map(({ id, token, more = {} }) => ({
  task_id: id,
  title: "Hook",
  prompt: "{{request}}",
  enabled: more.enabled ?? 1,
  schedule_json: JSON.stringify({
    type: "webhook",
    signature: null,
    ...(more.schedule as Json | undefined),
  }),
  project_id: "project-1",
  workspace_strategy_json: '{"type":"root"}',
  model_selection_json: '{"instanceId":"codex","model":"gpt-5"}',
  runtime_mode: "full-access",
  interaction_mode: "default",
  created_by: "user",
  creation_source: "web",
  created_at: new Date(START - HOUR).toISOString(),
  updated_at: new Date(START - HOUR).toISOString(),
  last_run_status: "never",
  run_count: 0,
  webhook_token: token,
  webhook_secret: more.secret ?? null,
}));

const bytesOf = (body: Body): Buffer =>
  "text" in body
    ? Buffer.from(body.text)
    : "hex" in body
      ? Buffer.from(body.hex, "hex")
      : Buffer.alloc(body.times, body.repeat);

/** Sent by hand, as a client library would rewrite the path and the headers. */
const exchange = (port: number, step: Step) =>
  new Promise<Buffer>((resolve, reject) => {
    const socket = NodeNet.connect(port, "127.0.0.1");
    const chunks: Buffer[] = [];
    const body = step.body === undefined ? undefined : bytesOf(step.body);
    const headers: Array<readonly [string, string]> = [
      ["host", "127.0.0.1:3773"],
      ["connection", "close"],
      ...(step.headers ?? []),
    ];
    if (body !== undefined) {
      headers.push(
        step.chunked ? ["transfer-encoding", "chunked"] : ["content-length", String(body.length)],
      );
    }
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.on("end", () => resolve(Buffer.concat(chunks)));
    // The server may close before it read a refused body.
    socket.on("error", (error) =>
      chunks.length === 0 ? reject(error) : resolve(Buffer.concat(chunks)),
    );
    const lines = headers.map(([name, value]) => `${name}: ${value}\r\n`).join("");
    socket.write(
      Buffer.from(`${step.method ?? "GET"} ${step.target} HTTP/1.1\r\n${lines}\r\n`, "latin1"),
    );
    if (body === undefined) return;
    if (!step.chunked) {
      socket.write(body);
      return;
    }
    for (let at = 0; at < body.length; at += 65_536) {
      const part = body.subarray(at, at + 65_536);
      socket.write(`${part.length.toString(16)}\r\n`);
      socket.write(part);
      socket.write("\r\n");
    }
    socket.write("0\r\n\r\n");
  });

const dechunk = (bytes: Buffer) => {
  const parts: Buffer[] = [];
  let rest = bytes;
  while (true) {
    const end = rest.indexOf("\r\n");
    const size = Number.parseInt(rest.subarray(0, end).toString("latin1"), 16);
    if (!(size > 0)) return Buffer.concat(parts);
    parts.push(rest.subarray(end + 2, end + 2 + size));
    rest = rest.subarray(end + 2 + size + 2);
  }
};

const read = (raw: Buffer) => {
  const split = raw.indexOf("\r\n\r\n");
  const [statusLine = "", ...lines] = raw.subarray(0, split).toString("latin1").split("\r\n");
  const headers: Record<string, string> = {};
  for (const line of lines) {
    const colon = line.indexOf(":");
    headers[line.slice(0, colon).toLowerCase()] = line.slice(colon + 1).trim();
  }
  let body = raw.subarray(split + 4);
  if (headers["transfer-encoding"] === "chunked") body = dechunk(body);
  if (body.length > 0 && headers["content-encoding"] === "gzip") body = NodeZlib.gunzipSync(body);
  for (const name of ["date", "connection", "keep-alive", "transfer-encoding"])
    delete headers[name];
  return { status: Number(statusLine.split(" ")[1]), headers, body: body.toString("utf8") };
};

/** What differs in every recording. */
const masked = (text: string) =>
  text
    .replace(/delivery:[0-9a-f]{8}-[0-9a-f-]{27}/gu, "delivery:<id>")
    .replace(/<(\/?)webhook-data-[0-9a-f]{12}/gu, "<$1webhook-data-<frame>");
const short = (text: string) => (text.length > 2_000 ? { characters: text.length } : text);

const environmentId = EnvironmentId.make(ENVIRONMENT);
class HooksApi extends HttpApi.make("environment").add(EnvironmentHttpApi.groups.webhooks) {}

const record = Effect.gen(function* () {
  yield* TestClock.setTime(START);
  const sql = yield* SqlClient.SqlClient;
  for (const row of rows) yield* sql`INSERT INTO scheduled_tasks ${sql.insert(row as never)}`;
  const secrets = new Map<string, string>();
  let launches: Array<string> = [];
  const layerServices = Layer.mergeAll(
    ManagedPolicy.layerTest(),
    Layer.mock(ThreadLaunchService.ThreadLaunchService)({
      launch: (input) =>
        Effect.sync(() => {
          launches.push(String(input.initialMessage?.text));
          return { threadId: ThreadId.make(`thread-${launches.length}`) } as never;
        }),
    }),
    Layer.mock(ManagedProjectFolders.ManagedProjectFolders)({
      namedProjectsRoot: "/projects",
      isScratchProject: () => Effect.succeed(false),
    }),
    Layer.mock(ThreadManagementService.ThreadManagementService)({
      getThreadShell: () => Effect.succeed({ projectId: "project-1", deletedAt: null } as never),
      getProjectThreadRecords: () => Effect.succeed({ runs: [] } as never),
    }),
    Layer.mock(SecretRequests.SecretRequests)({}),
    // What ortresd without Node says of every one.
    Layer.mock(Workflows.Workflows)({
      deliver: () => Effect.fail(new Workflows.WorkflowInputError({ problem: NO_ENGINE })),
    }),
    Layer.mock(ServerSecretStore.ServerSecretStore)({
      get: (name) =>
        Effect.sync(() =>
          Option.map(Option.fromUndefinedOr(secrets.get(name)), (value) =>
            new TextEncoder().encode(value),
          ),
        ),
    }),
    Layer.mock(ServerEnvironment.ServerEnvironment)({
      getEnvironmentId: Effect.succeed(environmentId),
    }),
    PlatformCrypto.layer,
    PlatformCrypto.layerSignature,
    Layer.succeed(Scheduler.Scheduler, { register: () => Effect.void }),
  );
  const layerApp = Layer.mergeAll(
    HttpApiBuilder.layer(HooksApi).pipe(
      Layer.provide(WebhookRoute.layer.pipe(Layer.provide(RelayDeliveryProof.layer))),
      Layer.provide(ServerHttp.layerApiBodyLimit),
    ),
    ServerHttp.layerBrowserApiCors,
    ServerHttp.layerHttpCompression,
    ServerHttp.layerUnloggedSignedRequests,
  ).pipe(
    Layer.provide(ScheduledTaskService.layer),
    Layer.provide(layerServices),
    Layer.provideMerge(NodeHttpPlatform.layer),
  );
  const context = yield* Layer.build(
    HttpRouter.serve(layerApp, { disableListenLog: true, disableLogger: true }).pipe(
      Layer.provideMerge(NodeHttpServer.layerTest),
    ),
  );
  const { address } = Context.get(context, HttpServer.HttpServer);
  const port = Number(new URL(HttpServer.formatAddress(address)).port);

  const recorded: Array<Json> = [];
  let last = 0;
  for (const step of steps) {
    launches = [];
    for (const [name, value] of Object.entries(step.secrets ?? {})) {
      if (value === null) secrets.delete(name);
      else secrets.set(name, value);
    }
    if (step.passes !== undefined) {
      const now = yield* Effect.clockWith((clock) => clock.currentTimeMillis);
      yield* TestClock.setTime(now + step.passes);
    }
    if (step.sql !== undefined) yield* sql.unsafe(step.sql);
    let answer: ReturnType<typeof read> | undefined;
    for (let sent = 0; sent < (step.times ?? 1); sent += 1) {
      answer = read(yield* Effect.promise(() => exchange(port, step)));
      // The run goes on after the answer.
      yield* Effect.promise(() => new Promise((resolve) => setTimeout(resolve, 25)));
    }
    const stored = yield* sql`SELECT rowid AS row, delivery_id, task_id, received_at, method, query,
      headers_json, body, body_bytes, body_truncated, outcome, signature_verified, error
      FROM scheduled_task_webhook_deliveries WHERE rowid > ${last} ORDER BY rowid`;
    const claims = yield* sql`SELECT relay_delivery_id, task_id, seen_at
      FROM scheduled_task_webhook_relay_deliveries ORDER BY relay_delivery_id`;
    last = Math.max(last, ...stored.map((row) => Number(row.row)));
    const { times: _times, ...once } = step;
    recorded.push({
      ...once,
      ...(step.times === undefined ? {} : { times: step.times }),
      answer: { ...answer, body: masked(answer?.body ?? "") },
      launches: launches.map((text) => short(masked(text))),
      deliveries: stored.map(({ row: _row, ...row }) => ({
        ...row,
        delivery_id: masked(String(row.delivery_id)),
        body: short(String(row.body)),
      })),
      claims: claims.map((claim) => claim.relay_delivery_id),
    });
  }
  return recorded;
});

const recorded = await Effect.runPromise(
  record.pipe(
    Effect.scoped,
    Effect.provide(
      Layer.mergeAll(
        SqlitePersistence.layerMemory,
        TestClock.layer(),
        ServerConfig.layerTest(process.cwd(), { prefix: "webhook-golden-" }).pipe(
          Layer.provideMerge(NodeServices.layer),
        ),
        Logger.layer([]),
      ),
    ),
  ) as Effect.Effect<Array<Json>>,
);
const golden = { now: START, environmentId: ENVIRONMENT, tasks: rows, steps: recorded };
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, null, 1)}\n`);
console.log(`${recorded.length} steps`);
