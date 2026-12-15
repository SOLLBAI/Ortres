// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalFetch:off globalJsonInEffect:off - CLI records raw RPC results and prints its own errors.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { RpcClient, RpcSerialization } from "effect/rpc";
import { Socket } from "effect/socket";
import { WsRpcGroup } from "@ortres/contracts";

const { values } = NodeUtil.parseArgs({
  options: {
    url: { type: "string" },
    "token-file": { type: "string" },
    cases: { type: "string" },
    out: { type: "string" },
    "frame-parts": { type: "boolean", default: false },
  },
});

function required(name: keyof typeof values): string {
  const value = values[name];
  if (typeof value !== "string" || value.length === 0) {
    throw new Error(`Missing --${name}.`);
  }
  return value;
}

type Case = {
  readonly name: string;
  readonly method: string;
  readonly payload?: unknown;
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readCases(path: string): ReadonlyArray<Case> {
  const parsed: unknown = JSON.parse(NodeFS.readFileSync(path, "utf8"));
  if (!Array.isArray(parsed)) {
    throw new Error("The cases file must be an array.");
  }
  return parsed.map((entry, index) => {
    if (!isRecord(entry) || typeof entry.name !== "string" || typeof entry.method !== "string") {
      throw new Error(`Case ${index + 1} needs string name and method.`);
    }
    return {
      name: entry.name,
      method: entry.method,
      ...(Object.hasOwn(entry, "payload") ? { payload: entry.payload } : {}),
    };
  });
}

function readStreamMethods(): ReadonlySet<string> {
  const schemaPath = NodePath.resolve(import.meta.dirname, "../../../rust/schema/index.json");
  const parsed: unknown = JSON.parse(NodeFS.readFileSync(schemaPath, "utf8"));
  if (!Array.isArray(parsed)) {
    throw new Error("rust/schema/index.json must be an array.");
  }
  const methods = parsed.flatMap((entry) =>
    isRecord(entry) && entry.stream === true && typeof entry.method === "string"
      ? [entry.method]
      : [],
  );
  return new Set(methods);
}

function encodeCause(cause: unknown): unknown {
  return JSON.parse(
    JSON.stringify(cause, (_key, value: unknown) =>
      value instanceof Error ? { ...value, message: value.message } : value,
    ),
  );
}

const url = required("url");
const tokenFile = required("token-file");
const casesPath = required("cases");
const outPath = required("out");
const frameParts = values["frame-parts"] === true;

const cases = readCases(casesPath);
const streamMethods = readStreamMethods();
const knownMethods = new Set(WsRpcGroup.requests.keys());
for (const entry of cases) {
  if (!knownMethods.has(entry.method)) {
    throw new Error(`Unknown RPC method in case '${entry.name}': ${entry.method}`);
  }
}

const token = NodeFS.readFileSync(tokenFile, "utf8").trim();
if (token.length === 0) {
  throw new Error("The token file is empty.");
}

const origin = new URL(url);
const ticketResponse = await fetch(`${origin.origin}/api/auth/websocket-ticket/rpc`, {
  method: "POST",
  headers: { authorization: `Bearer ${token}` },
});
if (!ticketResponse.ok) {
  throw new Error(`WebSocket ticket request failed: ${ticketResponse.status}`);
}
const ticketReply: unknown = await ticketResponse.json();
if (!isRecord(ticketReply) || typeof ticketReply.ticket !== "string") {
  throw new Error("WebSocket ticket reply has no ticket.");
}

const socketUrl = new URL(origin.origin);
socketUrl.protocol = socketUrl.protocol === "https:" ? "wss:" : "ws:";
socketUrl.pathname = "/ws";
socketUrl.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticketReply.ticket)}${
  frameParts ? "&frameParts=1" : ""
}`;

type Call = (input?: unknown) => unknown;

const layerSocket = Socket.layerWebSocket(socketUrl.toString()).pipe(
  Layer.provide(Socket.layerWebSocketConstructorGlobal),
);
const layerProtocol = RpcClient.layerProtocolSocket({ retryTransientErrors: false }).pipe(
  Layer.provide(layerSocket),
  Layer.provide(RpcSerialization.layerJson),
);

const program = Effect.gen(function* () {
  const client = yield* RpcClient.make(WsRpcGroup);

  const lines: string[] = [];
  for (const entry of cases) {
    const call = (client as unknown as Record<string, Call>)[entry.method];
    if (call === undefined) {
      throw new Error(`Unknown RPC method in case '${entry.name}': ${entry.method}`);
    }
    // Every WS RPC declares a payload schema; an omitted payload is the empty object.
    const result = call(entry.payload === undefined ? {} : entry.payload);
    const exit = streamMethods.has(entry.method)
      ? yield* Effect.exit(
          (result as Stream.Stream<unknown, never>).pipe(
            Stream.take(20),
            Stream.runCollect,
            Effect.map((chunks) => ({ chunks: Array.from(chunks) })),
          ),
        )
      : yield* Effect.exit(result as Effect.Effect<unknown>);
    lines.push(
      JSON.stringify({
        name: entry.name,
        method: entry.method,
        ...(entry.payload === undefined ? {} : { payload: entry.payload }),
        exit: Exit.isSuccess(exit) ? { ok: exit.value } : { err: encodeCause(exit.cause) },
      }),
    );
  }
  return lines;
});

const lines = await Effect.runPromise(program.pipe(Effect.scoped, Effect.provide(layerProtocol)));
NodeFS.writeFileSync(outPath, `${lines.join("\n")}\n`);
console.log(`Wrote ${lines.length} case${lines.length === 1 ? "" : "s"} to ${outPath}`);
