// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalFetch:off globalTimers:off - Records what this server's inference gateway answers against a made-up upstream, for ortresd without Node.
import "./rust-golden-home.ts";

// oxlint-disable-next-line t3code/namespace-node-imports -- NodeCrypto is the platform's layer below.
import * as NodeCryptoBuiltin from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  EnvironmentId,
  InferenceServerId,
  type InferenceServerSnapshot,
  ProviderInstanceId,
  ThreadId,
} from "@ortres/contracts";
import * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as ManagedRuntime from "effect/ManagedRuntime";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import {
  FetchHttpClient,
  HttpClient,
  HttpClientResponse,
  HttpRouter,
  HttpServer,
  HttpServerRequest,
} from "effect/http";
import * as NetAddress from "effect/net/NetAddress";
import * as SqlClient from "effect/sql/SqlClient";
import * as TestClock from "effect/testing/TestClock";

import * as ServerConfig from "../src/config.ts";
import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as ServerHttp from "../src/http.ts";
import * as InferenceAdmission from "../src/inference/InferenceAdmission.ts";
import * as InferenceGateway from "../src/inference/InferenceGateway.ts";
import * as InferenceRouting from "../src/inference/InferenceRouting.ts";
import * as InferenceServerRegistry from "../src/inference/InferenceServerRegistry.ts";
import * as InferenceStops from "../src/inference/InferenceStops.ts";
import * as McpSessionRegistry from "../src/mcp/McpSessionRegistry.ts";
import * as ThreadManagementService from "../src/orchestration-v2/ThreadManagementService.ts";
import { installHttp1FetchDispatcher } from "../src/outboundHttp.ts";
import * as InferenceRequests from "../src/persistence/InferenceRequests.ts";
import * as Sqlite from "../src/persistence/Sqlite.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-inference-gateway-golden.ts <output.json>");
}
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
/** Text as it is, or repeated, or bytes that are no text. */
type Piece =
  | string
  | { readonly hex: string }
  | { readonly repeat: string; readonly times: number };
/** One answer of the upstream. Each part is written by itself. */
interface Answer {
  readonly status: number;
  readonly headers: Readonly<Record<string, string>>;
  readonly parts: ReadonlyArray<Piece>;
  /** `end` closes in order, `cut` in the middle of the body, `hold` leaves it open. */
  readonly then: "end" | "cut" | "hold";
}
interface Case {
  readonly name: string;
  readonly method?: string;
  readonly path: string;
  readonly headers?: Readonly<Record<string, string>>;
  readonly body?: Piece;
  /** `reset` closes the connection without an answer. */
  readonly upstream?: ReadonlyArray<Answer | "reset">;
  /** Reads until this text came, then goes away. */
  readonly leavesAfter?: string;
}

const HOUR = 60 * 60 * 1_000;
const DAY = 24 * HOUR;
const encoder = new TextEncoder();
const bytesOf = (piece: Piece): Uint8Array =>
  typeof piece === "string"
    ? encoder.encode(piece)
    : "hex" in piece
      ? Buffer.from(piece.hex, "hex")
      : encoder.encode(piece.repeat.repeat(piece.times));
const sha256 = (bytes: Uint8Array | string) =>
  NodeCryptoBuiltin.createHash("sha256").update(bytes).digest("hex");

const seen: Array<Json> = [];
let script: Array<Answer | "reset"> = [];
const held = new Set<NodeNet.Socket>();
/** Of the client library or of the connection, and no part of what the gateway says. */
const TRANSPORT = new Set([
  "host",
  "connection",
  "content-length",
  "accept-language",
  "accept-encoding",
  "sec-fetch-mode",
  "user-agent",
  "traceparent",
  "b3",
]);
/** Hashes over a value that differs in every run, by when each was first seen. */
const affinities: Array<string> = [];
const affinity = (value: string) => {
  if (!affinities.includes(value)) affinities.push(value);
  return `affinity-${affinities.indexOf(value) + 1}`;
};
const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const shown = (bytes: Uint8Array) =>
  bytes.length > 16 * 1024
    ? { length: bytes.length, sha256: sha256(bytes) }
    : Buffer.from(bytes).toString("utf8");

const upstream = NodeNet.createServer((socket) => {
  let received = Buffer.alloc(0);
  let answered = false;
  socket.on("error", () => {});
  socket.on("close", () => held.delete(socket));
  socket.on("data", async (chunk) => {
    received = Buffer.concat([received, chunk]);
    const end = received.indexOf("\r\n\r\n");
    if (end === -1 || answered) return;
    const [first, ...lines] = received.subarray(0, end).toString("latin1").split("\r\n");
    const headers = Object.fromEntries(
      lines.map((line) => {
        const colon = line.indexOf(":");
        return [line.slice(0, colon).toLowerCase(), line.slice(colon + 1).trim()];
      }),
    );
    const body = received.subarray(end + 4);
    if (body.length < Number(headers["content-length"] ?? 0)) return;
    answered = true;
    const [method, path] = first!.split(" ");
    seen.push({
      method,
      path,
      headers: Object.fromEntries(
        Object.entries(headers)
          .filter(([name]) => !TRANSPORT.has(name))
          .map(([name, value]) => [
            name,
            name === "x-proxy-session-id" || name === "x-proxy-turn-id" ? affinity(value) : value,
          ])
          .toSorted(([a], [b]) => (a! < b! ? -1 : 1)),
      ),
      body: shown(body),
    });
    const answer = script.shift();
    if (answer === undefined || answer === "reset") {
      socket.destroy();
      return;
    }
    const head = Object.entries(answer.headers).map(([name, value]) => `${name}: ${value}\r\n`);
    socket.write(
      `HTTP/1.1 ${answer.status} Answer\r\n${head.join("")}connection: close\r\ntransfer-encoding: chunked\r\n\r\n`,
    );
    for (const part of answer.parts) {
      const bytes = bytesOf(part);
      socket.write(`${bytes.length.toString(16)}\r\n`);
      socket.write(bytes);
      socket.write("\r\n");
      await pause(5);
    }
    if (answer.then === "end") socket.end("0\r\n\r\n");
    else if (answer.then === "cut") socket.destroy();
    else held.add(socket);
  });
});
const listen = (server: NodeNet.Server) =>
  new Promise<number>((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      resolve((server.address() as NodeNet.AddressInfo).port);
    });
  });
const upstreamPort = await listen(upstream);
const freed = NodeNet.createServer();
const closedPort = await listen(freed);
await new Promise((resolve) => freed.close(resolve));

const id = InferenceServerId.make;
const up = "{{upstream}}";
const server = { baseUrl: `${up}/v1`, apiKey: "upstream-secret", enabled: true };
const world = {
  servers: {
    rtx: server,
    keyless: { ...server, apiKey: "" },
    unwatched: { ...server, watchdog: { enabled: false } },
    dead: {
      baseUrl: "{{closed}}/v1",
      apiKey: "dead-secret",
      enabled: true,
      fallbackServerId: "rtx",
    },
    lonely: { baseUrl: "{{closed}}/v1", apiKey: "dead-secret", enabled: true },
    // Not probed as ready, so its fallback goes first.
    down: { ...server, apiKey: "down-secret", fallbackServerId: "rtx" },
    locked: { ...server, apiKey: { provider: "vault", reference: "op://vault/item/field" } },
    wrong: { ...server, baseUrl: "ftp://127.0.0.1/v1" },
    full: server,
  },
  snapshots: [
    {
      id: "rtx",
      status: "ready",
      models: [{ id: "m", servedContextWindow: 1_000 }, { id: "wide" }],
      apiProtocols: ["chat-completions", "responses"],
    },
    { id: "dead", status: "ready", models: [{ id: "m" }], apiProtocols: ["chat-completions"] },
    { id: "down", status: "unreachable", models: [], apiProtocols: [] },
  ],
  threads: {
    "thread-plain": { shell: { activeRunId: null, lineage: {} } },
    "thread-run": { shell: { activeRunId: "run-1", lineage: {} } },
    "thread-loop": { shell: { activeRunId: "run-loop", lineage: {} } },
    "thread-scheduled": {
      shell: { activeRunId: "run-2", lineage: { relationshipToParent: "subagent" } },
      runs: [{ id: "run-2", userMessageId: "message-1" }],
      messages: [{ id: "message-1", scheduledTaskId: "task-1" }],
      contextTransfers: [
        {
          type: "subagent_spawn",
          targetThreadId: "thread-scheduled",
          sourcePoint: { threadId: "parent", runId: "parent-old" },
        },
        {
          type: "subagent_spawn",
          targetThreadId: "thread-scheduled",
          sourcePoint: { threadId: "parent", runId: "parent-run" },
        },
        {
          type: "subagent_result",
          targetThreadId: "thread-scheduled",
          sourcePoint: { threadId: "parent", runId: "other-run" },
        },
      ],
    },
  } as Record<string, Json>,
  /** Harness sessions of the instance `opencode`. */
  sessions: { ses_a: "thread-run" } as Record<string, string>,
  /** Who each credential is for. Those with a thread are issued with it. */
  credentials: {
    plain: { server: "rtx", thread: "thread-plain" },
    run: { server: "rtx", thread: "thread-run" },
    scheduled: { server: "rtx", thread: "thread-scheduled" },
    unknownThread: { server: "rtx", thread: "thread-gone" },
    background: { server: "rtx" },
    instance: { server: "rtx", instance: "opencode" },
    otherInstance: { server: "rtx", instance: "opencode_work" },
    keyless: { server: "keyless", thread: "thread-plain" },
    loop: { server: "rtx", thread: "thread-loop" },
    unwatched: { server: "unwatched", thread: "thread-plain" },
    dead: { server: "dead", thread: "thread-plain" },
    lonely: { server: "lonely", thread: "thread-plain" },
    down: { server: "down", thread: "thread-plain" },
    locked: { server: "locked", thread: "thread-plain" },
    wrong: { server: "wrong", thread: "thread-plain" },
    full: { server: "full", thread: "thread-plain" },
    revoked: { server: "rtx", thread: "thread-revoked" },
    released: { server: "rtx", instance: "released" },
    expired: { server: "rtx" },
  } as Record<string, { server: string; thread?: string; instance?: string }>,
};
const local = <A>(value: A): A =>
  JSON.parse(
    JSON.stringify(value)
      .replaceAll("{{upstream}}", `http://127.0.0.1:${upstreamPort}`)
      .replaceAll("{{closed}}", `http://127.0.0.1:${closedPort}`),
  ) as A;

let now = 1_000;
const threadsLayer = Layer.mock(ThreadManagementService.ThreadManagementService)({
  getThreadShell: (threadId) => Effect.succeed((world.threads[threadId]?.shell ?? null) as never),
  getThreadRecords: (threadId) =>
    Effect.succeed({
      runs: [],
      messages: [],
      contextTransfers: [],
      ...world.threads[threadId],
    } as never),
});
const layerRegistry = Layer.effect(
  McpSessionRegistry.McpSessionRegistry,
  McpSessionRegistry.__testing.make({ now: () => now }),
).pipe(
  Layer.provide(
    Layer.mergeAll(
      Layer.succeed(HttpServer.HttpServer, {
        address: NetAddress.inetAddressFromIpStringUnsafe("0.0.0.0", 43123),
        serve: (() => Effect.void) as HttpServer.HttpServer["Service"]["serve"],
      }),
      Layer.succeed(ServerEnvironment.ServerEnvironment, {
        getEnvironmentId: Effect.succeed(EnvironmentId.make("environment-1")),
        getDescriptor: Effect.die("unused"),
      }),
    ),
  ),
);
const layerSecrets = Layer.mock(SecretResolver.SecretResolver)({
  read: (references) => Effect.succeed(references.map(() => undefined)) as never,
  label: () => Effect.succeed("Vault") as never,
});
const layerSnapshots = Layer.mock(InferenceServerRegistry.InferenceServerRegistry)({
  current: Effect.succeed(world.snapshots as unknown as ReadonlyArray<InferenceServerSnapshot>),
});
const layerAdmission = Layer.effect(
  InferenceAdmission.InferenceAdmission,
  InferenceAdmission.__testing
    .make({ capacity: () => Effect.succeed(1), publish: () => Effect.void })
    .pipe(
      Effect.map((admission) =>
        InferenceAdmission.InferenceAdmission.of({
          ...admission,
          admit: Effect.fn("admit")((ticket: InferenceAdmission.AdmissionTicket) =>
            ticket.serverId === "full"
              ? Effect.fail(
                  new InferenceAdmission.InferenceAdmissionError({
                    reason: "queue_full",
                    message: "Too many requests wait for this server.",
                  }),
                )
              : admission.admit(ticket),
          ),
        }),
      ),
    ),
);

installHttp1FetchDispatcher();
const scope = await Effect.runPromise(Scope.make());
const runtime = ManagedRuntime.make(
  HttpRouter.serve(
    InferenceGateway.routeLayer.pipe(
      Layer.provide(ServerHttp.layerBrowserApiCors),
      Layer.provide(ServerHttp.layerHttpCompression),
    ),
    { disableListenLog: true },
  ).pipe(
    Layer.provide(
      InferenceGateway.layer.pipe(Layer.provide([FetchHttpClient.layer, InferenceRouting.layer])),
    ),
    Layer.provideMerge(
      NodeHttpServer.layer(() => NodeHttp.createServer(), { host: "127.0.0.1", port: 0 }),
    ),
    Layer.provideMerge(
      ServerSettings.layerTest({ inferenceServers: local(world.servers) as never }),
    ),
    Layer.provideMerge(InferenceStops.layer),
    Layer.provideMerge(layerRegistry),
    Layer.provideMerge(InferenceRequests.layer),
    Layer.provideMerge(Sqlite.layerMemory),
    Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortres-golden-gateway-" })),
    Layer.provide([layerAdmission, layerSecrets, layerSnapshots, threadsLayer]),
    Layer.provideMerge(NodeServices.layer),
    Layer.provide(NodeCrypto.layer),
    Layer.provide(Logger.layer([])),
  ),
);
const services = await runtime.context();
const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
const registry = Context.get(services, McpSessionRegistry.McpSessionRegistry);
const stops = Context.get(services, InferenceStops.InferenceStops);

const servers: Record<string, unknown> = local(world.servers);
const tokens: Record<string, string> = {};
const issueAll = async () => {
  for (const [name, { server, thread, instance }] of Object.entries(world.credentials)) {
    const inferenceServer = { id: id(server), config: servers[server] as never };
    if (thread !== undefined) {
      const issued = await runtime.runPromise(
        registry.issue({
          threadId: ThreadId.make(thread),
          providerInstanceId: ProviderInstanceId.make("replay"),
          inferenceServer,
        } as never),
      );
      tokens[name] = issued.config.inferenceGateway!.token;
      tokens[`${name}Mcp`] = issued.config.authorizationHeader.replace(/^Bearer /u, "");
      continue;
    }
    const lease = await Effect.runPromise(Scope.make());
    const held = await runtime.runPromise(
      registry
        .issueBackgroundInference(
          inferenceServer,
          instance === undefined ? undefined : ProviderInstanceId.make(instance),
        )
        .pipe(Scope.provide(lease)),
    );
    tokens[name] = held.token;
    if (name === "released") await Effect.runPromise(Scope.close(lease, Exit.void));
  }
};
// Before the others, whose time it would take too.
const { expired, ...lasting } = world.credentials;
const all = world.credentials;
world.credentials = { expired: expired! };
await issueAll();
now += 2 * DAY;
world.credentials = lasting as typeof all;
await issueAll();
world.credentials = all;
await runtime.runPromise(registry.revokeThread(ThreadId.make("thread-revoked")));
await runtime.runPromise(
  registry
    .attributeHarnessSessions(ProviderInstanceId.make("opencode"), (session: string) =>
      Effect.succeed(
        world.sessions[session] === undefined ? undefined : ThreadId.make(world.sessions[session]!),
      ),
    )
    .pipe(Scope.provide(scope)),
);
const fill = (text: string) =>
  text.replace(/\{\{(\w+)\}\}/gu, (_, name: string) => {
    if (tokens[name] === undefined) throw new Error(`No credential is named ${name}.`);
    return tokens[name];
  });

const data = (event: unknown) => `data: ${JSON.stringify(event)}\n\n`;
const DONE = "data: [DONE]\n\n";
const SSE = { "content-type": "text/event-stream" };
const JSON_TYPE = { "content-type": "application/json" };
const answer = (
  parts: ReadonlyArray<Piece>,
  headers: Readonly<Record<string, string>> = SSE,
  status = 200,
  then: Answer["then"] = "end",
): Answer => ({ status, headers, parts, then });
const delta = (content: string) => data({ choices: [{ delta: { content } }] });
const usage = {
  prompt_tokens: 15,
  completion_tokens: 2,
  prompt_tokens_details: { cached_tokens: 3 },
  completion_tokens_details: { reasoning_tokens: 1 },
};
const CHAT = [
  data({ choices: [{ delta: { role: "assistant" } }] }),
  delta("Hi"),
  data({ choices: [{ delta: {}, finish_reason: "stop" }] }),
  data({ choices: [], usage }),
  DONE,
];
const CHAT_BODY = JSON.stringify({
  choices: [{ message: { content: "Hi" }, finish_reason: "stop" }],
  usage,
});
const EMPTY_BODY = JSON.stringify({
  choices: [{ message: { content: "" }, finish_reason: "stop" }],
  usage,
});
const chatBody = (more: Json = {}) => JSON.stringify({ model: "m", stream: true, ...more });
const post = (
  name: string,
  credential: string,
  body: Piece,
  upstream: Case["upstream"] = [answer(CHAT)],
  more: Partial<Case> = {},
): Case => ({
  name,
  method: "POST",
  path: `${world.credentials[credential]!.server}/v1/chat/completions`,
  body,
  upstream,
  ...more,
  headers: {
    authorization: `Bearer {{${credential}}}`,
    "content-type": "application/json",
    ...more.headers,
  },
});
const route = (credential: string, name: string) => ({
  path: `${world.credentials[credential]!.server}/v1/${name}`,
});

const longName = "a_tool_whose_name_is_far_too_long_for_the_limit_of_sixty_four";
const NAMESPACED = {
  model: "m",
  instructions: "Be brief.",
  tools: [
    { type: "function", name: "plain", parameters: {} },
    {
      type: "namespace",
      name: "mcp__t3_code",
      description: "Tools",
      tools: [
        { type: "function", name: "echo_x", description: "Echo", parameters: { b: 1, a: 1.5e21 } },
        { type: "function", name: longName },
        { type: "custom", name: "kept" },
      ],
    },
  ],
  input: [
    { role: "user", content: "Hé 😀 \ud83d" },
    {
      type: "function_call",
      call_id: "c0",
      namespace: "mcp__t3_code",
      name: "echo_x",
      arguments: "{}",
    },
    { type: "function_call", call_id: "c1", name: "plain", arguments: "{}" },
  ],
  "10": "index keys come first",
  "2": 1e-7,
};
const flatCall = {
  type: "function_call",
  call_id: "c1",
  name: "mcp__t3_code__echo_x",
  arguments: '{"text":"\\ud83d"}',
};
const RESPONSES = [
  data({ type: "response.created", response: { id: "resp_1", output: [] } }),
  `event: x\r\ndata:${JSON.stringify({ type: "response.output_item.added", item: flatCall })}\r\n\r\n`,
  data({ type: "response.function_call_arguments.delta", delta: "{}" }),
  data({ type: "response.function_call_arguments.done", name: "mcp__t3_code__echo_x" }),
  data({ type: "response.output_text.delta", delta: "mcp__t3_code__ is only text" }),
  "data: mcp__t3_code__ is no JSON\n\n",
  data({
    type: "response.completed",
    response: {
      id: "resp_1",
      output: [flatCall, { type: "message" }],
      usage: {
        input_tokens: 7,
        output_tokens: 4,
        input_tokens_details: { cached_tokens: 5 },
        output_tokens_details: { reasoning_tokens: 2 },
      },
    },
  }),
];
/** Splits text into parts of `size` bytes, through characters and lines. */
const split = (text: string, size: number): Array<Piece> => {
  const bytes = Buffer.from(text, "utf8");
  const parts: Array<Piece> = [];
  for (let at = 0; at < bytes.length; at += size) {
    parts.push({ hex: bytes.subarray(at, at + size).toString("hex") });
  }
  return parts;
};
const ANTHROPIC = [
  `event: message_start\n${data({ type: "message_start", message: { usage: { input_tokens: 9, cache_read_input_tokens: 4, cache_creation_input_tokens: 2 } } })}`,
  data({ type: "content_block_delta", delta: { type: "thinking_delta", thinking: "Hm" } }),
  data({ type: "content_block_delta", delta: { type: "text_delta", text: "Hi" } }),
  data({ type: "message_delta", usage: { output_tokens: 6 } }),
  data({ type: "message_stop" }),
];
const refused = (fields: Json, status = 400) => answer([JSON.stringify(fields)], JSON_TYPE, status);
const plainBody = (more: Json = {}) => JSON.stringify({ model: "m", messages: [], ...more });
const LOOP = Array.from({ length: 40 }, () => delta("[],".repeat(100)));

const cases: ReadonlyArray<Case> = [
  post(
    "chat.stream",
    "plain",
    chatBody({ messages: [{ role: "system", content: "S" }] }),
    undefined,
    {
      headers: {
        accept: "text/event-stream",
        cookie: "t3=session",
        "openai-beta": "x",
        "anthropic-beta": "y",
        "anthropic-version": "2023-06-01",
        "x-proxy-session-id": "spoofed",
        "x-proxy-turn-id": "spoofed",
        "x-forwarded-for": "10.0.0.1",
        "x-custom": "never",
        origin: "http://evil.test",
      },
    },
  ),
  post("chat.split", "plain", chatBody(), [
    answer(split(`${delta("Hé 😀")}${data({ choices: [], usage })}${DONE}`, 7)),
  ]),
  post("chat.noNewlineAtEnd", "plain", chatBody(), [
    answer([delta("Hi"), `data: ${JSON.stringify({ choices: [], usage })}`]),
  ]),
  post("chat.usageAskedFor", "plain", chatBody({ stream_options: { include_usage: false } })),
  post("chat.usageAdded", "plain", chatBody({ stream_options: { other: 1 }, z: 1 })),
  post("chat.optionsNull", "plain", chatBody({ stream_options: null })),
  post("chat.reasoning", "plain", chatBody(), [
    answer([data({ choices: [{ delta: { reasoning_content: "Hm" } }] }), DONE]),
  ]),
  post("chat.tools", "plain", chatBody(), [
    answer([
      data({ choices: [{ delta: { tool_calls: [{ function: { name: "f" } }] } }] }),
      data({ choices: [{ finish_reason: "tool_calls" }] }),
    ]),
  ]),
  post("chat.buffered", "plain", plainBody(), [answer([CHAT_BODY], JSON_TYPE)]),
  post("chat.keyless", "keyless", chatBody()),
  post("chat.apiKeyHeader", "plain", chatBody(), undefined, {
    headers: { authorization: "Basic x", "x-api-key": " {{plain}} " },
  }),
  post("chat.bearerSpelling", "plain", chatBody(), undefined, {
    headers: { authorization: "bEaReR    {{plain}}" },
  }),
  post(
    "completions.stream",
    "plain",
    chatBody({ prompt: "p" }),
    [answer([data({ choices: [{ text: "Hi" }] }), data({ choices: [], usage }), DONE])],
    route("plain", "completions"),
  ),
  post(
    "completions.buffered",
    "plain",
    plainBody(),
    [answer([JSON.stringify({ choices: [{ text: "Hi", finish_reason: "x" }], usage })], JSON_TYPE)],
    route("plain", "completions"),
  ),
  post(
    "responses.namespaces",
    "plain",
    JSON.stringify({ ...NAMESPACED, stream: true }),
    [answer(split(RESPONSES.join(""), 97))],
    route("plain", "responses"),
  ),
  post(
    "responses.namespacesBuffered",
    "plain",
    JSON.stringify(NAMESPACED),
    [
      answer(
        [
          JSON.stringify({
            id: "resp_2",
            status: "completed",
            output: [flatCall],
            usage: { input_tokens: 1, output_tokens: 2 },
          }),
        ],
        JSON_TYPE,
      ),
    ],
    route("plain", "responses"),
  ),
  post(
    "responses.namespaceCollides",
    "plain",
    JSON.stringify({
      ...NAMESPACED,
      stream: true,
      tools: [...NAMESPACED.tools, { type: "function", name: "mcp__t3_code__echo_x" }],
    }),
    [answer(RESPONSES)],
    route("plain", "responses"),
  ),
  post(
    "messages.stream",
    "plain",
    chatBody({ system: "S", max_tokens: 5 }),
    [answer(ANTHROPIC)],
    route("plain", "messages"),
  ),
  post(
    "messages.buffered",
    "background",
    plainBody({ tools: [] }),
    [
      answer(
        [
          JSON.stringify({
            content: [{ type: "text", text: "Hi" }],
            stop_reason: "end_turn",
            usage: { input_tokens: 9, cache_read_input_tokens: 1, output_tokens: 3 },
          }),
        ],
        JSON_TYPE,
      ),
    ],
    route("background", "messages"),
  ),

  {
    name: "models.listed",
    path: "rtx/v1/models?x=1",
    headers: { authorization: "Bearer {{plain}}", accept: "application/json", cookie: "a=b" },
    upstream: [
      answer(['{"data":[]}'], { ...JSON_TYPE, "set-cookie": "a=b", "x-kept": "1", etag: "e" }),
    ],
  },
  {
    name: "models.failed",
    path: "rtx/v1/models",
    headers: { authorization: "Bearer {{plain}}" },
    upstream: [answer(["busy"], {}, 503)],
  },
  {
    name: "models.redirected",
    path: "rtx/v1/models",
    headers: { authorization: "Bearer {{plain}}" },
    upstream: [answer([], { location: "/elsewhere" }, 307)],
  },
  {
    name: "models.unreachable",
    path: "lonely/v1/models",
    headers: { authorization: "Bearer {{lonely}}" },
  },
  {
    name: "models.cut",
    path: "rtx/v1/models",
    headers: { authorization: "Bearer {{plain}}" },
    upstream: [answer(["{"], JSON_TYPE, 200, "cut")],
  },

  post("refused.noCredential", "plain", chatBody(), [], { headers: { authorization: "" } }),
  ...["unknown", "", "  "].map((token, index) =>
    post(`refused.credential${index}`, "plain", chatBody(), [], {
      headers: { authorization: `Bearer ${token}` },
    }),
  ),
  ...["expired", "revoked", "released"].map((name) =>
    post(`refused.${name}`, name, chatBody(), []),
  ),
  post("refused.mcpCredential", "plain", chatBody(), [], {
    headers: { authorization: "Bearer {{plainMcp}}" },
  }),
  post("refused.otherServer", "plain", chatBody(), [], route("keyless", "chat/completions")),
  post("refused.unknownServer", "plain", chatBody(), [], { path: "nobody/v1/chat/completions" }),
  post("refused.route", "plain", chatBody(), [], route("plain", "embeddings")),
  post("refused.path", "plain", chatBody(), [], { path: "rtx/v2/chat/completions" }),
  post("refused.dots", "plain", chatBody(), [], { path: "rtx/v1/../../admin" }),
  post("refused.method", "plain", chatBody(), [], { ...route("plain", "models") }),
  {
    name: "refused.getGeneration",
    path: "rtx/v1/responses",
    headers: { authorization: "Bearer {{plain}}" },
  },
  {
    name: "refused.headModels",
    method: "HEAD",
    path: "rtx/v1/models",
    headers: { authorization: "Bearer {{plain}}" },
  },
  post("refused.encodedServer", "plain", chatBody(), [], { path: "%72tx/v1/embeddings" }),
  post("refused.lockedKey", "locked", chatBody(), []),
  post("refused.wrongAddress", "wrong", chatBody(), []),
  post("refused.full", "full", chatBody(), []),
  post("refused.tooLarge", "plain", { repeat: "0123456789abcdef", times: 2 * 1024 * 1024 + 1 }, []),
  post("body.large", "plain", { repeat: "0123456789abcdef", times: 64 * 1024 }, [
    answer([CHAT_BODY], JSON_TYPE),
  ]),
  post("body.notJson", "plain", "{", [refused({ error: "no" })]),
  post("body.empty", "plain", "", [refused({ error: "no" })]),
  post("body.list", "plain", "[1]", [refused({ error: "no" })]),

  post("retry.param", "plain", plainBody({ metadata: { a: 1 }, seed: 2 }), [
    refused({ error: { param: "metadata", type: "invalid_request_error" } }),
    answer([CHAT_BODY], JSON_TYPE),
  ]),
  post("retry.location", "plain", plainBody({ store: true }), [
    refused({ loc: ["body", "store"] }, 422),
    refused({ error: { param: "store" } }),
  ]),
  post("retry.requiredField", "plain", plainBody(), [refused({ error: { param: "messages" } })]),
  post("retry.absentField", "plain", plainBody(), [refused({ error: { param: "metadata" } })]),
  post("retry.streaming", "plain", chatBody({ metadata: {} }), [
    refused({ error: { param: "metadata" } }),
  ]),
  post("retry.empty", "plain", plainBody(), [
    answer([EMPTY_BODY], JSON_TYPE),
    answer([CHAT_BODY], JSON_TYPE),
  ]),
  post("retry.emptyTwice", "plain", plainBody(), [
    answer([EMPTY_BODY], JSON_TYPE),
    answer([EMPTY_BODY], JSON_TYPE),
  ]),
  post("retry.largeAnswer", "plain", plainBody(), [
    answer([{ repeat: " ", times: 1024 * 1024 }, EMPTY_BODY], JSON_TYPE),
  ]),

  post("upstream.error", "plain", chatBody(), [
    answer(
      ['{"error":"overloaded"}'],
      { ...JSON_TYPE, "retry-after": "3", "set-cookie": "a" },
      500,
    ),
  ]),
  post("upstream.tooLong", "plain", plainBody(), [refused({ error: "context" }, 413)]),
  post("upstream.redirect", "plain", chatBody(), [answer([], { location: "/v1/x" }, 307)]),
  post("upstream.redirectBuffered", "plain", plainBody(), [answer([], { location: "/v1/x" }, 302)]),
  post("upstream.noContentType", "plain", chatBody(), [answer(CHAT, {})]),
  post("upstream.reset", "plain", chatBody(), ["reset"]),
  post("upstream.cut", "plain", chatBody(), [answer([delta("Hi")], SSE, 200, "cut")]),
  post("upstream.cutBuffered", "plain", plainBody(), [answer(["{"], JSON_TYPE, 200, "cut")]),
  post("upstream.unreachable", "lonely", chatBody(), []),

  post("fallback.unreachable", "dead", chatBody()),
  post("fallback.notReady", "down", chatBody()),
  post("fallback.wide", "dead", chatBody({ model: "wide", max_tokens: 1e6 })),
  post("fallback.windowTooSmall", "dead", chatBody({ max_completion_tokens: 1_000 }), []),
  post("fallback.otherModel", "dead", chatBody({ model: "x" }), []),
  post("fallback.otherProtocol", "dead", chatBody(), [], route("dead", "messages")),
  post(
    "affinity.issuer",
    "dead",
    chatBody({ previous_response_id: "resp_1" }),
    [answer(RESPONSES)],
    route("dead", "responses"),
  ),
  post(
    "affinity.unknown",
    "dead",
    chatBody({ previous_response_id: "resp_unknown" }),
    [],
    route("dead", "responses"),
  ),

  post("attribution.run", "run", chatBody()),
  post("attribution.sameRun", "run", chatBody()),
  post("attribution.scheduled", "scheduled", chatBody()),
  post("attribution.unknownThread", "unknownThread", chatBody()),
  post("attribution.instance", "instance", chatBody()),
  post("attribution.session", "instance", chatBody(), undefined, {
    headers: { "x-opencode-session-id": "ses_a" },
  }),
  post("attribution.unknownSession", "instance", chatBody(), undefined, {
    headers: { "x-opencode-session-id": "ses_b" },
  }),
  post("attribution.sessionElsewhere", "otherInstance", chatBody(), undefined, {
    headers: { "x-opencode-session-id": "ses_a" },
  }),
  post("attribution.sessionOfThread", "plain", chatBody(), undefined, {
    headers: { "x-opencode-session-id": "ses_a" },
  }),

  post("stop.loop", "loop", chatBody(), [answer(LOOP, SSE, 200, "hold")]),
  post("stop.retryRefused", "loop", chatBody(), []),
  post(
    "stop.loopOfMessages",
    "plain",
    chatBody(),
    [
      answer(
        Array.from({ length: 40 }, () =>
          data({
            type: "content_block_delta",
            delta: { type: "text_delta", text: "[],".repeat(100) },
          }),
        ),
        SSE,
        200,
        "hold",
      ),
    ],
    route("plain", "messages"),
  ),
  post(
    "stop.reasoning",
    "plain",
    chatBody(),
    [
      answer(
        Array.from({ length: 100 }, (_, index) =>
          data({
            type: "response.reasoning_text.delta",
            delta: Array.from({ length: 300 }, (_, at) => `${index * 1000 + at * 7}`).join(" "),
          }),
        ),
        SSE,
        200,
        "hold",
      ),
    ],
    route("plain", "responses"),
  ),
  post("stop.unwatched", "unwatched", chatBody(), [answer([...LOOP, DONE])]),

  post("leaves.midStream", "plain", chatBody(), [answer([delta("Hi")], SSE, 200, "hold")], {
    leavesAfter: "Hi",
  }),
  post("leaves.afterTheEnd", "plain", chatBody(), [answer(CHAT, SSE, 200, "hold")], {
    leavesAfter: "[DONE]",
  }),
  post("leaves.freedTheSlot", "plain", chatBody()),
];

const TIMES = ["queue_wait_ms", "ttft_ms", "decode_ms", "duration_ms"];
const takeRows = () =>
  runtime.runPromise(
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      const rows = yield* sql<Json>`SELECT * FROM inference_requests ORDER BY rowid`;
      yield* sql`DELETE FROM inference_requests`;
      return rows.map(({ request_id: requestId, received_at: receivedAt, ...row }) => {
        if (!/^[0-9a-f-]{36}$/u.test(String(requestId)) || typeof receivedAt !== "number") {
          throw new Error("A row has no id or no time");
        }
        // Only whether each was measured: they differ in every run.
        for (const name of TIMES) row[name] = typeof row[name] === "number" ? "measured" : null;
        return row;
      });
    }),
  );
const rowsOnce = async (count: number) => {
  const rows: Array<Json> = [];
  for (let tries = 0; tries < 400 && rows.length < count; tries += 1) {
    rows.push(...(await takeRows()));
    if (rows.length < count) await pause(5);
  }
  return rows;
};

const recorded: Array<Json> = [];
for (const one of cases) {
  script = [...(one.upstream ?? [])];
  const leaving = new AbortController();
  const answered = await new Promise<Json>((resolve, reject) => {
    const url = new URL(origin);
    const body = one.body === undefined ? undefined : Buffer.from(bytesOf(one.body));
    const request = NodeHttp.request(
      {
        host: url.hostname,
        port: url.port,
        method: one.method ?? "GET",
        path: `/inference/${one.path}`,
        headers: {
          ...Object.fromEntries(
            Object.entries(one.headers ?? {}).map(([name, value]) => [name, fill(value)]),
          ),
          ...(body === undefined ? {} : { "content-length": body.length }),
        },
        signal: leaving.signal,
        agent: false,
      },
      (response) => {
        const chunks: Array<Buffer> = [];
        const finish = (ended: string) => {
          const headers = Object.fromEntries(
            Object.entries(response.headers).filter(
              ([name]) =>
                ![
                  "date",
                  "connection",
                  "transfer-encoding",
                  "content-length",
                  "keep-alive",
                ].includes(name),
            ),
          );
          resolve({
            status: response.statusCode,
            headers,
            body: shown(Buffer.concat(chunks)),
            ended,
          });
        };
        response.on("data", (chunk: Buffer) => {
          chunks.push(chunk);
          if (one.leavesAfter !== undefined && Buffer.concat(chunks).includes(one.leavesAfter)) {
            finish("left");
            leaving.abort();
          }
        });
        response.on("end", () => finish("complete"));
        response.on("error", () => finish("broken"));
      },
    );
    request.on("error", (error) => {
      if (one.name !== "refused.tooLarge" && !leaving.signal.aborted) reject(error);
    });
    request.end(body);
  });
  // Every generation that got past the credential leaves a row, so wait only for those.
  const listed = one.name.startsWith("models.");
  const early = one.name.startsWith("refused.") && one.name !== "refused.full";
  const attempts = one.name.startsWith("retry.") && (one.upstream?.length ?? 0) > 1 ? 2 : 1;
  const rows = await rowsOnce(listed || early ? 0 : attempts);
  rows.push(...(await takeRows()));
  if (script.length > 0) throw new Error(`${one.name} left answers of the upstream unasked for`);
  recorded.push({ ...one, answered, seen: seen.splice(0), rows });
  for (const socket of held) socket.destroy();
}
const stopped: Json = {};
for (const thread of Object.keys(world.threads)) {
  const stop = await runtime.runPromise(stops.latest(ThreadId.make(thread)));
  stopped[thread] = stop === null || stop === undefined ? null : { ...stop, at: "measured" };
}
await Effect.runPromise(Scope.close(scope, Exit.void));
await runtime.dispose();
upstream.close();

type Step =
  | { readonly passes: number }
  | { readonly push: string }
  | { readonly end: true }
  | { readonly fail: true }
  | { readonly leave: true };
interface Timed {
  readonly name: string;
  readonly stream?: boolean;
  /** Whether the upstream answers its headers before the first step. */
  readonly answers: boolean;
  readonly steps: ReadonlyArray<Step>;
}
const passes = (ms: number): Step => ({ passes: ms });
const push = (text: string): Step => ({ push: text });
const timed: ReadonlyArray<Timed> = [
  { name: "headers.held", answers: false, steps: [passes(299_999), passes(1)] },
  { name: "headers.left", answers: false, steps: [passes(10), { leave: true }] },
  {
    name: "content.never",
    answers: true,
    steps: [passes(299_000), push(": keepalive\n\n"), passes(10_000)],
  },
  {
    name: "idle.afterContent",
    answers: true,
    steps: [
      passes(1_500),
      push(delta("a")),
      passes(119_000),
      push(": keepalive\n\n"),
      passes(10_000),
    ],
  },
  {
    name: "idle.keptAlive",
    answers: true,
    steps: [
      passes(1_000),
      push(delta("a")),
      passes(119_000),
      push(delta("b")),
      passes(119_000),
      push(DONE),
      { end: true },
    ],
  },
  {
    name: "ends.times",
    answers: true,
    steps: [
      passes(250),
      push(data({ choices: [{ delta: { role: "assistant" } }] })),
      passes(250),
      push(delta("a")),
      passes(1_000),
      push(DONE),
      passes(100),
      { end: true },
    ],
  },
  {
    name: "ends.fails",
    answers: true,
    steps: [passes(20), push(delta("a")), passes(20), { fail: true }],
  },
  {
    name: "ends.left",
    answers: true,
    steps: [passes(20), push(delta("a")), passes(30), { leave: true }],
  },
  {
    name: "ends.leftAfterTheEnd",
    answers: true,
    steps: [passes(20), push(delta("a")), push(DONE), passes(30), { leave: true }],
  },
];

const playTimed = Effect.fn("playTimed")(
  function* (one: Timed) {
    const rows = yield* Queue.unbounded<InferenceRequests.InferenceRequestRecord>();
    const asked = yield* Deferred.make<void>();
    const reply = yield* Deferred.make<Response>();
    let aborted = false;
    let control!: ReadableStreamDefaultController<Uint8Array>;
    const response = new Response(
      new ReadableStream<Uint8Array>({
        start: (controller) => {
          control = controller;
        },
      }),
      { headers: SSE },
    );
    const client = HttpClient.make((request, _url, signal) =>
      Effect.gen(function* () {
        signal.addEventListener("abort", () => {
          aborted = true;
        });
        yield* Deferred.succeed(asked, undefined);
        return HttpClientResponse.fromWeb(request, yield* Deferred.await(reply));
      }),
    );
    const config = { baseUrl: "http://rtx.test/v1", apiKey: "rtx-key", enabled: true };
    const gateway = yield* Layer.build(
      InferenceGateway.layer.pipe(
        Layer.provide(InferenceRouting.layer),
        Layer.provide([
          Layer.succeed(HttpClient.HttpClient, client),
          ServerSettings.layerTest({ inferenceServers: { [id("rtx")]: config } }),
          layerSnapshots,
          InferenceStops.layer,
          NodeCrypto.layer,
          layerSecrets,
          Layer.mock(InferenceRequests.InferenceRequestLog)({
            record: (row) => Queue.offer(rows, row).pipe(Effect.asVoid),
          }),
          Layer.mock(InferenceAdmission.InferenceAdmission)({ admit: () => Effect.void }),
          Layer.mock(McpSessionRegistry.McpSessionRegistry)({
            resolveInference: () =>
              Effect.succeed({
                serverId: id("rtx"),
                pinned: config,
                threadId: ThreadId.make("thread-plain"),
              }),
          }),
        ]),
      ),
    ).pipe(Effect.map((context) => Context.get(context, InferenceGateway.InferenceGateway)));
    const requestScope = yield* Scope.make();
    let text = "";
    let status: number | null = null;
    const ended = yield* Deferred.make<string>();
    const client_ = yield* Effect.gen(function* () {
      const answered = yield* gateway.handle(
        HttpServerRequest.fromWeb(
          new Request("http://gateway.test/inference/rtx/v1/chat/completions", {
            method: "POST",
            headers: { authorization: "Bearer x", "content-type": "application/json" },
            body: chatBody(),
          }),
        ),
      );
      status = answered.status;
      if (answered.body._tag === "Uint8Array") {
        text = new TextDecoder().decode(answered.body.body);
        yield* Deferred.succeed(ended, "complete");
        return;
      }
      if (answered.body._tag !== "Stream") throw new Error("An answer without a body");
      const read = yield* Stream.runForEach(Stream.orDie(answered.body.stream), (chunk) =>
        Effect.sync(() => {
          text += new TextDecoder().decode(chunk);
        }),
      ).pipe(Effect.exit);
      yield* Deferred.succeed(ended, Exit.isSuccess(read) ? "complete" : "broken");
    }).pipe(Scope.provide(requestScope), Effect.forkChild({ startImmediately: true }));
    // The streams of the platform go on in later turns of the event loop.
    const settle = Effect.promise(() => new Promise((resolve) => setTimeout(resolve, 5)));
    yield* Deferred.await(asked);
    if (one.answers) yield* Deferred.succeed(reply, response);
    yield* settle;
    let how: string | undefined;
    for (const step of one.steps) {
      if ("passes" in step) yield* TestClock.adjust(step.passes);
      else if ("push" in step) yield* Effect.sync(() => control.enqueue(encoder.encode(step.push)));
      else if ("end" in step) yield* Effect.sync(() => control.close());
      else if ("fail" in step) yield* Effect.sync(() => control.error(new Error("reset")));
      else {
        yield* Fiber.interrupt(client_);
        how = "left";
      }
      yield* settle;
    }
    yield* Scope.close(requestScope, Exit.void);
    yield* settle;
    how ??= Option.getOrUndefined(yield* Deferred.await(ended).pipe(Effect.timeoutOption(0)));
    const { requestId: _, ...row } = yield* Queue.take(rows);
    if ((yield* Queue.size(rows)) > 0) throw new Error(`${one.name} left more than one row`);
    return { ...one, answered: { status, body: text, ended: how ?? "open" }, aborted, row };
  },
  Effect.scoped,
  Effect.provide([TestClock.layer(), Logger.layer([])]),
);

const timedRecorded: Array<unknown> = [];
for (const one of timed) {
  timedRecorded.push(await Effect.runPromise(playTimed(one)));
}

const golden = {
  world,
  requestBody: chatBody(),
  cases: recorded,
  stopped,
  timed: timedRecorded,
};
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, null, 2)}\n`);
console.log(`${recorded.length} requests and ${timedRecorded.length} timed ones: ${output}`);
process.exit(0);
