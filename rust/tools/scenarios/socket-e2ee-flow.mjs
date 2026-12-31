/** The app's own client on an end-to-end encrypted socket, and what ends or refuses such a socket. */
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { bearer } from "./auth-requests.mjs";
import { unwrapExit } from "./harness.mjs";

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

/** The client's modules, with the `effect` that they use themselves. */
async function loadClient(repoRoot) {
  const folder = NodePath.join(repoRoot, "packages/client-runtime");
  const { resolve } = NodeModule.createRequire(NodePath.join(folder, "package.json"));
  const load = (file) => import(NodeURL.pathToFileURL(file).href);
  const [Cause, Effect, Exit, Layer, Socket, session, model, e2ee] = await Promise.all([
    load(resolve("effect/Cause")),
    load(resolve("effect/Effect")),
    load(resolve("effect/Exit")),
    load(resolve("effect/Layer")),
    load(resolve("effect/socket/Socket")),
    load(NodePath.join(folder, "src/rpc/session.ts")),
    load(NodePath.join(folder, "src/connection/model.ts")),
    load(NodePath.join(repoRoot, "packages/shared/src/socketE2ee.ts")),
  ]);
  return { Cause, Effect, Exit, Layer, Socket, session, model, e2ee };
}

/** A WebSocket that notes what is on the wire, and passes each frame through `change` first. */
class WatchedSocket extends WebSocket {
  constructor(url, protocols, wire) {
    super(url, protocols);
    this.wire = wire;
    this.addEventListener("message", ({ data }) => wire.received.push(data));
    wire.closed = new Promise((resolve) => {
      this.addEventListener("close", ({ code, reason }) => resolve({ code, reason }));
    });
  }

  send(data) {
    for (const frame of this.wire.change?.(data) ?? [data]) {
      this.wire.sent.push(frame);
      super.send(frame);
    }
  }
}

const bytesOf = (frame) =>
  ArrayBuffer.isView(frame)
    ? Buffer.from(frame.buffer, frame.byteOffset, frame.byteLength)
    : Buffer.from(frame);

/** What anyone between the client and the server learns of the frames in one direction. */
function seen(frames) {
  const records = frames.slice(1).map((frame) => bytesOf(frame));
  return {
    text: frames.some((frame) => typeof frame === "string"),
    hello: bytesOf(frames[0])[0].toString(16),
    records: records.length > 0,
    counted: records.every((record, index) => record.readBigUInt64BE(1) === BigInt(index)),
    readable: records.some((record) => record.includes("_tag") || record.includes("lorem")),
  };
}

const upgradeAnswer = (url, headers) =>
  new Promise((resolve, reject) => {
    const request = NodeHttp.request(url, {
      headers: {
        connection: "Upgrade",
        upgrade: "websocket",
        "sec-websocket-version": "13",
        "sec-websocket-key": Buffer.alloc(16, 1).toString("base64"),
        ...headers,
      },
      timeout: 15_000,
    });
    request.on("timeout", () => reject(new Error("The upgrade got no answer")));
    request.on("error", reject);
    request.on("upgrade", (response, socket) => {
      socket.on("error", () => {});
      socket.destroy();
      resolve({ status: response.statusCode });
    });
    request.on("response", (response) => {
      let text = "";
      response.setEncoding("utf8");
      response.on("data", (data) => (text += data));
      response.on("end", () => {
        resolve({ status: response.statusCode, body: text === "" ? null : JSON.parse(text) });
      });
    });
    request.end();
  });

export const socketE2eeFlow = {
  name: "socket-e2ee",
  async run({ startPeer, repoRoot }, record) {
    const { Cause, Effect, Exit, Layer, Socket, session, model, e2ee } = await loadClient(repoRoot);
    const server = await startPeer();
    try {
      const { origin, client } = server;
      const setMode = async (e2eeMode) =>
        unwrapExit(
          await client.request("server.updateSettings", { patch: { e2eeMode } }),
          "server.updateSettings",
        );
      await setMode("prefer");
      const config = unwrapExit(await client.request("server.getConfig"), "server.getConfig");
      const { environmentId } = config.environment;
      const identityKey = config.transportSecurity?.identityPublicKey;
      check(typeof identityKey === "string", "The server names no identity key");

      const socketUrl = async (parameters = {}) => {
        const response = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
          method: "POST",
          headers: bearer(server.token),
        });
        check(response.ok, `No ticket: HTTP ${response.status}`);
        const { ticket } = await response.json();
        const query = new URLSearchParams({
          orchestrationProtocol: "2",
          wsTicket: ticket,
          ...parameters,
        });
        return `${origin.replace(/^http/, "ws")}/ws?${query}`;
      };

      /** Runs `use` on a session of the app's client. `wire` tells what went over its socket. */
      const withSession = async ({ key = identityKey, change }, use) => {
        const wire = { sent: [], received: [], change };
        const constructor = (url, protocols) => new WatchedSocket(url, protocols, wire);
        const url = await socketUrl();
        const exit = await Effect.runPromiseExit(
          Effect.gen(function* () {
            const factory = yield* session.make();
            const opened = yield* factory.connect({
              environmentId,
              label: "Scenario",
              httpBaseUrl: origin,
              socketUrl: url,
              httpAuthorization: null,
              target: new model.PrimaryConnectionTarget({
                environmentId,
                label: "Scenario",
                httpBaseUrl: origin,
                wsBaseUrl: origin.replace(/^http/, "ws"),
              }),
              e2eeServerIdentityKey: key,
            });
            return yield* use(opened, wire);
          }).pipe(
            Effect.scoped,
            Effect.timeout("40 seconds"),
            Effect.provide(
              Layer.merge(
                Layer.succeed(Socket.WebSocketConstructor, constructor),
                e2ee.layerE2eeCrypto,
              ),
            ),
          ),
        );
        return { exit, wire };
      };
      const succeeded = ({ exit }) => {
        if (Exit.isSuccess(exit)) return exit.value;
        throw new Error(`The session failed: ${Cause.pretty(exit.cause)}`);
      };

      const contents = "lorem ipsum ".repeat(20_000);
      const folder = NodePath.join(server.tmp, "e2ee-workspace");
      NodeFS.mkdirSync(folder, { recursive: true });
      NodeFS.writeFileSync(NodePath.join(folder, "large.txt"), contents);
      const work = (opened) =>
        Effect.gen(function* () {
          const initial = yield* opened.initialConfig;
          yield* opened.probe;
          const read = yield* opened.client["projects.readFile"]({
            cwd: folder,
            relativePath: "large.txt",
          });
          return {
            sameServer: initial.environment.environmentId === environmentId,
            wholeFile: read.contents === contents,
          };
        });

      const first = await withSession({}, work);
      record("a session", succeeded(first));
      record("on the wire", {
        fromClient: seen(first.wire.sent),
        fromServer: seen(first.wire.received),
      });

      const again = await withSession({}, work);
      record("a second session", succeeded(again));
      record("keys of the second session are new", {
        client: !bytesOf(first.wire.sent[0]).equals(bytesOf(again.wire.sent[0])),
        server: !bytesOf(first.wire.received[0])
          .subarray(0, 66)
          .equals(bytesOf(again.wire.received[0]).subarray(0, 66)),
      });

      const otherKey = e2ee.encodeIdentityKey(
        e2ee.identityPublicKeyFromSeed(new Uint8Array(32).fill(7)),
      );
      const mistaken = await withSession({ key: otherKey }, work);
      record("another key than the client knows", {
        refused: Exit.isFailure(mistaken.exit),
        sent: mistaken.wire.sent.length,
      });

      /** Changes one frame once the session works, and tells how the server ends the socket. */
      const spoiled = async (spoil) => {
        let armed = false;
        const change = (frame) => {
          if (!armed) return [frame];
          armed = false;
          return spoil(frame);
        };
        const { exit, wire } = await withSession({ change }, (opened, watched) =>
          Effect.gen(function* () {
            yield* opened.initialConfig;
            armed = true;
            const answer = yield* Effect.exit(opened.probe);
            return {
              answered: Exit.isSuccess(answer),
              close: yield* Effect.promise(() => watched.closed),
            };
          }),
        );
        check(wire.sent.length > 2, "The session sent nothing to spoil");
        return succeeded({ exit });
      };
      record(
        "a tampered frame",
        await spoiled((frame) => {
          const bytes = Uint8Array.from(bytesOf(frame));
          bytes[bytes.length - 1] ^= 1;
          return [bytes];
        }),
      );
      record(
        "a frame cut short",
        await spoiled((frame) => [Uint8Array.from(bytesOf(frame).subarray(0, 12))]),
      );
      record(
        "a frame left out",
        await spoiled((frame) => {
          const bytes = Uint8Array.from(bytesOf(frame));
          bytes[8] += 1;
          return [bytes];
        }),
      );
      record("a frame in the clear", await spoiled(() => ['{"_tag":"Ping"}']));
      record("a session after those", succeeded(await withSession({}, work)));

      /** The close of a socket that asks for encryption and sends `frame` first. */
      const withoutHandshake = async (frame) => {
        const socket = new WebSocket(await socketUrl({ e2ee: "1" }));
        return new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error("The socket stayed open")), 14_000);
          let answered = false;
          socket.addEventListener("open", () => socket.send(frame));
          socket.addEventListener("message", () => (answered = true));
          socket.addEventListener("close", ({ code, reason }) => {
            clearTimeout(timer);
            resolve({ answered, code, reason });
          });
        });
      };
      record("text instead of a handshake", await withoutHandshake('{"_tag":"Ping"}'));
      record("a hello of another version", await withoutHandshake(new Uint8Array(66).fill(0xc1)));

      const answerTo = async (parameters, headers = {}) =>
        upgradeAnswer((await socketUrl(parameters)).replace(/^ws/, "http"), headers);
      const remote = { "x-forwarded-for": "100.101.1.2" };
      // A client that claims its socket is encrypted already is not believed.
      const forged = { "x-ortres-sidecar-e2ee": "1", "x-ortres-sidecar": "ab".repeat(32) };
      record("preferred: a remote client in the clear", await answerTo({}, remote));
      await setMode("require");
      record("required: a remote client in the clear", await answerTo({}, remote));
      record("required: e2ee=0", await answerTo({ e2ee: "0" }, remote));
      record("required: a remote client encrypted", await answerTo({ e2ee: "1" }, remote));
      record("required: forged headers", await answerTo({}, { ...remote, ...forged }));
      record("required: this machine in the clear", await answerTo({}));
      record("required: a session", succeeded(await withSession({}, work)));
      await setMode("off");
      record("off: encrypted", await answerTo({ e2ee: "1" }));
      const refused = await withSession({}, work);
      record("off: the client does not go on in the clear", {
        refused: Exit.isFailure(refused.exit),
        sent: refused.wire.sent.length,
      });
    } finally {
      await server.stop();
    }
  },
};
