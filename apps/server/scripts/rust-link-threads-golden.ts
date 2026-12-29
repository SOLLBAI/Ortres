// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real routes for linked environments' threads answer, for the Rust port.
import * as NodeFS from "node:fs";
import * as NodeZlib from "node:zlib";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  EventId,
  OrchestrationV2ThreadStreamItem,
  PEER_LINK_THREAD_HISTORY_ROUTE,
  PEER_LINK_THREAD_ITEM_ROUTE,
  PEER_LINK_THREAD_STREAM_ROUTE,
  ThreadId,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as Etag from "effect/http/Etag";
import * as HttpPlatform from "effect/http/HttpPlatform";
import * as HttpRouter from "effect/http/HttpRouter";

import * as EnvironmentAuth from "../src/auth/EnvironmentAuth.ts";
import * as ServerSecretStore from "../src/auth/ServerSecretStore.ts";
import * as ServerConfig from "../src/config.ts";
import * as ServerEnvironment from "../src/environment/ServerEnvironment.ts";
import * as ServerHttp from "../src/http.ts";
import { idleThreadProjection, liveThreadShell } from "../src/mcp/McpToolAccess.testkit.ts";
import * as ThreadManagement from "../src/orchestration-v2/ThreadManagementService.ts";
import { buildBoundedThreadStreamSnapshot } from "../src/orchestration-v2/ThreadStream.ts";
import * as LinkThreadHttp from "../src/peer/linkThreadHttp.ts";
import * as OrchestrationEventStore from "../src/persistence/OrchestrationEventStore.ts";
import * as Sqlite from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as ServerSettings from "../src/serverSettings.ts";

const [output] = process.argv.slice(2);
if (output === undefined) throw new Error("Usage: rust-link-threads-golden.ts <output.json>");

// The threads by name: what the port's own double does for each is in link_thread_http_tests.rs.
const shellOf = (id: string) => ({
  ...liveThreadShell(ThreadId.make(id), { activeRunId: null }),
  title: "Trên máy 😀",
});
const box = shellOf("thread:box");
const fails = Effect.fail(new Error("unreadable") as never);
const archived = {
  sequence: 8,
  commandId: null,
  event: {
    id: EventId.make("event:8"),
    type: "thread.archived" as const,
    threadId: box.id,
    occurredAt: DateTime.makeUnsafe(0),
    payload: idleThreadProjection(box).thread,
  },
};
const layerThreads = Layer.mock(ThreadManagement.ThreadManagementService)({
  getThreadShell: (threadId) => {
    if (threadId === "thread:unreadable") return fails;
    if (threadId === "thread:deleted") {
      return Effect.succeed({ ...shellOf(threadId), deletedAt: DateTime.makeUnsafe(0) });
    }
    return Effect.succeed(threadId === "thread:missing" ? null : shellOf(threadId));
  },
  ensureLegacyTranscript: () => Effect.void,
  getThreadSnapshotWindow: (threadId) =>
    threadId === "thread:broken"
      ? fails
      : Effect.succeed({
          snapshotSequence: 7,
          projection: idleThreadProjection(shellOf(threadId)),
        } as never),
  streamStoredEventsFrom: (input) =>
    input?.threadId === "thread:breaks"
      ? Stream.make(archived).pipe(Stream.concat(Stream.fail(new Error("gone") as never)))
      : Stream.make(archived),
  getThreadHistoryPage: (threadId, cursor) =>
    threadId === "thread:broken"
      ? fails
      : Effect.succeed({
          snapshotSequence: 7,
          items: [],
          hasMoreHistory: false,
          nextCursor: cursor,
        }),
  getTurnItem: ({ threadId }) =>
    threadId === "thread:broken" ? fails : Effect.succeed({ item: null }),
});

const layerServices = EnvironmentAuth.layer.pipe(
  Layer.provide(ManagedPolicy.layerTest()),
  Layer.provide(Sqlite.layerMemory),
  Layer.provideMerge(ServerSecretStore.layer),
  Layer.provideMerge(ServerEnvironment.layerIdentity),
  Layer.provideMerge(ServerSettings.layerTest({ linkedEnvironmentsEnabled: true })),
  Layer.provideMerge(layerThreads),
  Layer.provideMerge(Layer.mock(OrchestrationEventStore.OrchestrationEventStore)({})),
  Layer.provideMerge(ServerConfig.layerTest(process.cwd(), { prefix: "ortres-links-golden-" })),
);

type Live =
  | EnvironmentAuth.EnvironmentAuth
  | OrchestrationEventStore.OrchestrationEventStore
  | ServerSettings.ServerSettingsService
  | ThreadManagement.ThreadManagementService;
let live = Context.empty() as Context.Context<Live>;
const layerRoutes = Layer.mergeAll(
  Layer.effectDiscard(
    Effect.map(Effect.context<Live>(), (context) => {
      live = context;
    }),
  ),
  LinkThreadHttp.layer,
).pipe(
  Layer.provide(ServerHttp.layerBrowserApiCors),
  Layer.provide(ServerHttp.layerHttpCompression),
  Layer.provide(layerServices),
  Layer.provideMerge(
    HttpPlatform.layer.pipe(
      Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
      Layer.provideMerge(Etag.layerWeak),
    ),
  ),
  Layer.provide(Logger.layer([])),
);

const random = await Effect.runPromise(
  SecureRandom.SecureRandom.pipe(Effect.provide(SecureRandom.layerWebCrypto)),
);
const web = HttpRouter.toWebHandler(layerRoutes, { disableLogger: true });
const secureRandom = Context.make(SecureRandom.SecureRandom, random);
const run = <A, E>(effect: Effect.Effect<A, E, Live>) =>
  Effect.runPromise(Effect.provideContext(effect, live));
const ask = (path: string, headers: Record<string, string>) =>
  web.handler(
    new Request(`http://127.0.0.1${path}`, { headers }),
    Context.merge(secureRandom, live) as never,
  );

const steps: Array<unknown> = [];
const tokens = new Map<string, string>();
const send = async (
  step: string,
  path: string,
  options: {
    /** Whose bearer; `nobody` sends none. */
    readonly as?: string;
    readonly headers?: Record<string, string>;
  } = {},
) => {
  const { as = "link", headers = {} } = options;
  const token = tokens.get(as);
  const response = await ask(path, {
    ...headers,
    ...(token === undefined ? {} : { authorization: `Bearer ${token}` }),
  });
  const bytes = Buffer.from(await response.arrayBuffer());
  const text = (
    response.headers.get("content-encoding") === "gzip" ? NodeZlib.gunzipSync(bytes) : bytes
  ).toString("utf8");
  const isStream = response.headers.get("content-type") === "text/event-stream";
  if (isStream && !text.includes(": ping\n\n")) throw new Error(`${step} sent no heartbeat`);
  const answered = Object.fromEntries(
    [...response.headers].filter(([name]) => name !== "content-length"),
  );
  // The time differs in every run; the port checks that there is one.
  if (answered["t3-link-expires-at"] !== undefined) answered["t3-link-expires-at"] = "";
  steps.push({
    step,
    path,
    as,
    headers,
    status: response.status,
    answered,
    // Where the heartbeat falls among the events is chance.
    body: text.replaceAll(": ping\n\n", ""),
  });
};
const settings = async (linkedEnvironments: boolean) => {
  await run(
    Effect.flatMap(ServerSettings.ServerSettingsService, (service) =>
      service.updateSettings({ linkedEnvironmentsEnabled: linkedEnvironments }),
    ),
  );
  steps.push({ linkedEnvironments });
};

const STREAM = PEER_LINK_THREAD_STREAM_ROUTE;
const HISTORY = PEER_LINK_THREAD_HISTORY_ROUTE;
const ITEM = PEER_LINK_THREAD_ITEM_ROUTE;

try {
  await ask(STREAM, {});
  tokens.set("forged", "aaaa.bbbb");
  for (const [name, access, peerLink] of [
    ["link", "read-only", true],
    ["fullLink", "full-access", true],
    ["app", "full-access", false],
  ] as const) {
    const { token } = await run(
      Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) =>
        auth.issueMcpClientSession({
          label: name,
          access,
          peerLink,
          client: { deviceType: "bot" },
        }),
      ),
    );
    tokens.set(name, token);
    steps.push({ session: name, access, peerLink });
  }
  const { token } = await run(
    Effect.flatMap(EnvironmentAuth.EnvironmentAuth, (auth) => auth.issueSession({})),
  );
  tokens.set("person", token);

  const box = "thread=thread%3Abox";
  for (const [name, path, more] of [
    ["stream", STREAM, ""],
    ["history", HISTORY, "&cursor=a%20b%2Bc"],
    ["item", ITEM, "&item=item%3A1"],
  ] as const) {
    const to = (query: string) => `${path}?${query}${more}`;
    await send(`${name}.link`, to(box));
    await send(`${name}.fullLink`, to(box), { as: "fullLink" });
    await send(`${name}.gzip`, to(box), { headers: { "accept-encoding": "gzip" } });
    await send(`${name}.nobody`, to(box), { as: "nobody" });
    await send(`${name}.forged`, to(box), { as: "forged" });
    await send(`${name}.person`, to(box), { as: "person" });
    await send(`${name}.app`, to(box), { as: "app" });
    await send(`${name}.origin`, to(box), { headers: { origin: "https://app.example" } });
    await send(`${name}.originNobody`, to(box), { as: "nobody", headers: { origin: "null" } });
    await send(`${name}.noQuery`, path);
    await send(`${name}.noThread`, to("other=1"));
    await send(`${name}.emptyThread`, to("thread="));
    await send(`${name}.blankThread`, to("thread=%20"));
    await send(`${name}.untrimmedThread`, to("thread=%20thread%3Abox"));
    await send(`${name}.missing`, to("thread=thread%3Amissing"));
    await send(`${name}.deleted`, to("thread=thread%3Adeleted"));
    await send(`${name}.unreadable`, to("thread=thread%3Aunreadable"));
    await send(`${name}.broken`, to("thread=thread%3Abroken"));
    await send(`${name}.repeated`, to(`${box}&thread=thread%3Amissing`));
    await send(`${name}.unicode`, to("thread=thread%3A%C3%A9%F0%9F%98%80+x"));
    await send(`${name}.secondMark`, `${path}?${box}${more}?thread=x&cursor=y&item=z`);
  }
  await send("stream.breaks", `${STREAM}?thread=thread%3Abreaks`);
  await send("history.noCursor", `${HISTORY}?${box}`);
  await send("history.emptyCursor", `${HISTORY}?${box}&cursor=`);
  await send("history.long", `${HISTORY}?${box}&cursor=${"c".repeat(2000)}`);
  await send("history.long.gzip", `${HISTORY}?${box}&cursor=${"c".repeat(2000)}`, {
    headers: { "accept-encoding": "gzip" },
  });
  await send("item.noItem", `${ITEM}?${box}`);
  await send("item.emptyItem", `${ITEM}?${box}&item=`);
  await send("item.blankItem", `${ITEM}?${box}&item=%20`);
  await send("item.untrimmedItem", `${ITEM}?${box}&item=%20x`);

  await settings(false);
  await send("off.link", `${STREAM}?${box}`);
  await send("off.app", `${STREAM}?${box}`, { as: "app" });
  await send("off.noThread", STREAM);
  await settings(true);
  await send("on.link", `${ITEM}?${box}&item=x`);
} finally {
  await web.dispose();
}

const encodeItem = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadStreamItem));
/** What the port's double sends for `thread:box`. */
const items = [
  buildBoundedThreadStreamSnapshot({ snapshotSequence: 7, projection: idleThreadProjection(box) }),
  { kind: "event" as const, sequence: 8, event: archived.event },
].map((item) => encodeItem(item));
NodeFS.writeFileSync(output, `${JSON.stringify({ items, steps }, undefined, 2)}\n`);
console.log(`${steps.length} steps`);
