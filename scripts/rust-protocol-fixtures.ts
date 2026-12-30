// @effect-diagnostics nodeBuiltinImport:off globalTimers:off globalJsonInEffect:off
// Records how effect's RpcServer answers raw WebSocket frames, as golden
// fixtures for the Rust port in rust/crates/ortres-protocol.
// Usage: node scripts/rust-protocol-fixtures.ts
import * as NodeSocketServer from "@effect/platform-node/NodeSocketServer";
import { splitSocketFrame } from "@ortres/shared/socketFrameParts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as Rpc from "effect/rpc/Rpc";
import * as RpcGroup from "effect/rpc/RpcGroup";
import * as RpcSerialization from "effect/rpc/RpcSerialization";
import * as RpcServer from "effect/rpc/RpcServer";
import * as NodeFS from "node:fs";
import * as NodeURL from "node:url";

class TestError extends Schema.TaggedError<TestError>()("TestError", {
  reason: Schema.String,
}) {}

const Group = RpcGroup.make(
  Rpc.make("test.echo", {
    payload: { text: Schema.String },
    success: Schema.Struct({ text: Schema.String }),
  }),
  Rpc.make("test.void"),
  Rpc.make("test.fail", { error: TestError }),
  Rpc.make("test.die"),
  Rpc.make("test.slow"),
  Rpc.make("test.count", { payload: { n: Schema.Number }, success: Schema.Number, stream: true }),
  Rpc.make("test.countFail", { success: Schema.Number, error: TestError, stream: true }),
);

const Handlers = Group.toLayer({
  "test.echo": ({ text }) => Effect.succeed({ text }),
  "test.void": () => Effect.void,
  "test.fail": () => Effect.fail(new TestError({ reason: "nope" })),
  "test.die": () => Effect.die(new Error("boom")),
  "test.slow": () => Effect.never,
  "test.count": ({ n }) => Stream.fromIterable(Array.from({ length: n }, (_, i) => i + 1)),
  "test.countFail": () =>
    Stream.make(1, 2).pipe(Stream.concat(Stream.fail(new TestError({ reason: "stopped" })))),
});

const PORT = 38990;
// Rpcs without a payload schema decode `null`; `{}` fails with "Expected null".
const request = (id: unknown, tag: string, payload: unknown = null, extra = {}) =>
  JSON.stringify({ _tag: "Request", id, tag, payload, headers: [], ...extra });

// Each case runs on its own socket. Each step sends its frames, then waits
// until the server has been quiet for SETTLE_MS and records what arrived.
const cases: Record<string, Array<Array<string>>> = {
  echo: [[request("1", "test.echo", { text: "xin chào 你好" })]],
  void: [[request("1", "test.void")]],
  fail: [[request("1", "test.fail")]],
  die: [[request("1", "test.die")]],
  invalidPayload: [[request("1", "test.echo", {})]],
  unknownTag: [[request("1", "no.such.method")]],
  numericId: [[request(7, "test.void")]],
  invalidId: [[request({ x: 1 }, "test.void")]],
  badJson: [["{"]],
  unknownMessage: [[JSON.stringify({ _tag: "Nope" })]],
  ping: [[JSON.stringify({ _tag: "Ping" })]],
  batch: [[`[${request("1", "test.void")},${request("2", "test.echo", { text: "b" })}]`]],
  streamWaitsForAck: [
    [request("1", "test.count", { n: 3 })],
    [JSON.stringify({ _tag: "Ack", requestId: "1" })],
  ],
  streamFailure: [
    [request("1", "test.countFail")],
    [JSON.stringify({ _tag: "Ack", requestId: "1" })],
  ],
  interrupt: [[request("1", "test.slow")], [JSON.stringify({ _tag: "Interrupt", requestId: "1" })]],
  interruptUnknown: [[JSON.stringify({ _tag: "Interrupt", requestId: "9" })]],
  notification: [[request("", "test.echo", { text: "x" }, { isNotification: true })]],
  discard: [[request("1", "test.slow", null, { discard: true })]],
  eofThenRequest: [[JSON.stringify({ _tag: "Eof" }), request("1", "test.void")]],
};

const SETTLE_MS = 250;

const runCase = (steps: Array<Array<string>>) =>
  new Promise<Array<{ send: Array<string>; receive: Array<string> }>>((resolve, reject) => {
    const socket = new WebSocket(`ws://127.0.0.1:${PORT}`);
    const transcript: Array<{ send: Array<string>; receive: Array<string> }> = [];
    let received: Array<string> = [];
    let quiet: ReturnType<typeof setTimeout> | undefined;
    let index = 0;
    const settle = () => {
      clearTimeout(quiet);
      quiet = setTimeout(() => {
        transcript[index - 1]!.receive = received;
        received = [];
        next();
      }, SETTLE_MS);
    };
    const next = () => {
      if (index === steps.length) {
        socket.close();
        resolve(transcript);
        return;
      }
      const send = steps[index++]!;
      transcript.push({ send, receive: [] });
      for (const frame of send) socket.send(frame);
      settle();
    };
    socket.onmessage = (event) => {
      received.push(String(event.data));
      settle();
    };
    socket.onerror = () => reject(new Error("socket error"));
    socket.onopen = next;
  });

const ServerLive = RpcServer.layer(Group, { disableTracing: true, disableFatalDefects: true }).pipe(
  Layer.provide(Handlers),
  Layer.provide(RpcServer.layerProtocolSocketServer),
  Layer.provide(RpcSerialization.layerJson),
  Layer.provide(NodeSocketServer.layerWebSocket({ port: PORT, host: "127.0.0.1" })),
);

const program = Effect.gen(function* () {
  const fixtures: Record<string, unknown> = {};
  for (const [name, steps] of Object.entries(cases)) {
    fixtures[name] = yield* Effect.promise(() => runCase(steps));
  }
  const out = NodeURL.fileURLToPath(
    new URL("../rust/crates/ortres-protocol/tests/fixtures/server.json", import.meta.url),
  );
  NodeFS.writeFileSync(out, `${JSON.stringify(fixtures, null, 2)}\n`);
  // Small part sizes keep the vectors readable; the splitting rule is the same.
  const frameInputs = [
    "short",
    "abcdefghijklmnopqrstuvwxyz",
    "xin chào thế giới ơi",
    "你好世界你好世界",
    "a😀b😀c😀d😀e",
  ];
  const splits = frameInputs.flatMap((frame) =>
    [4, 8, 12].map((partBytes) => ({
      frame,
      partBytes,
      parts: splitSocketFrame(frame, partBytes),
    })),
  );
  NodeFS.writeFileSync(
    out.replace("server.json", "frame-parts.json"),
    `${JSON.stringify(splits, null, 2)}\n`,
  );
  yield* Effect.log(`wrote ${Object.keys(fixtures).length} cases to ${out}`);
}).pipe(Effect.provide(ServerLive));

await Effect.runPromise(program);
process.exit(0);
