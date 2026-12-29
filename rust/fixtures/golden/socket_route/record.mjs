// Records how a throwaway Node server refuses, serves and ends `/ws`, on an empty home and without
// network. Run from the repository root: node rust/fixtures/golden/socket_route/record.mjs
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

import { authClient, bearer, comparable } from "../../../tools/scenarios/auth-requests.mjs";
import { sleep, startBackend, unwrapExit } from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const repoRoot = NodePath.resolve(here, "../../../..");
const REMOTE = { "x-forwarded-for": "192.168.1.23" };
const PROTOCOL = { orchestrationProtocol: "2" };
const HEADERS = [
  "access-control-allow-origin",
  "cache-control",
  "content-type",
  "sec-websocket-protocol",
  "www-authenticate",
];

const server = await startBackend({ backend: "node", repoRoot });
const recorded = {};
try {
  const { client, origin, token } = server;
  const auth = authClient(server, repoRoot, () => {});
  const admin = bearer(token);
  const setSettings = async (patch) =>
    unwrapExit(await client.request("server.updateSettings", { patch }), "server.updateSettings");

  /** The answer to an upgrade, and its socket when the server took it. */
  const upgrade = (query, headers = {}) =>
    new Promise((resolve, reject) => {
      const request = NodeHttp.request(`${origin}/ws?${new URLSearchParams(query)}`, {
        agent: false,
        headers: {
          connection: "Upgrade",
          upgrade: "websocket",
          "sec-websocket-version": "13",
          "sec-websocket-key": NodeCrypto.randomBytes(16).toString("base64"),
          ...headers,
        },
      });
      const answer = (response, body) => ({
        status: response.statusCode,
        headers: Object.fromEntries(
          HEADERS.flatMap((name) =>
            response.headers[name] === undefined ? [] : [[name, response.headers[name]]],
          ),
        ),
        body: body === "" ? null : comparable(JSON.parse(body)),
      });
      request.on("error", reject);
      request.on("upgrade", (response, socket, head) => {
        socket.on("error", () => {});
        resolve({ answer: answer(response, ""), socket, head });
      });
      request.on("response", (response) => {
        let text = "";
        response.setEncoding("utf8");
        response.on("data", (data) => (text += data));
        response.on("end", () => resolve({ answer: answer(response, text) }));
      });
      request.end();
    });

  const reader = await auth.pair("Reader", ["orchestration:read"]);
  const gone = await auth.pair("Gone");
  const goneTicket = await auth.ticketFor(bearer(gone));
  const sessionOf = async (label) => {
    let following;
    const { payload } = await new Promise((resolve) => {
      following = client.stream("subscribeAuthAccess", {}, resolve);
    });
    following.interrupt();
    return payload.clientSessions.find((session) => session.client.label === label);
  };
  const revoke = async (label) =>
    auth.call(undefined, 200, "POST", "/api/auth/clients/revoke", {
      headers: admin,
      json: { sessionId: (await sessionOf(label)).sessionId },
    });
  await revoke("Gone");

  /** `<ticket>` and the like stand for a credential, which each case gets anew. */
  const credentials = {
    "<ticket>": () => auth.ticketFor(admin),
    "<media ticket>": () => auth.ticketFor(admin, "/media"),
    "<ticket for any use>": () => auth.ticketFor(admin, ""),
    "<revoked ticket>": () => goneTicket,
    "<token>": () => token,
    "<revoked token>": () => gone,
  };
  const filled = async (values) => {
    const entries = await Promise.all(
      Object.entries(values).map(async ([name, value]) => {
        const [slot] = /<[a-z ]+>/.exec(value) ?? [];
        return [name, slot === undefined ? value : value.replace(slot, await credentials[slot]())];
      }),
    );
    return Object.fromEntries(entries);
  };

  const REQUIRED = { e2eeMode: "require" };
  const PRIVATE = { remoteTransportPolicy: "private-e2ee-only" };
  const upgrades = [
    ["no protocol", { query: {} }],
    ["another protocol", { query: { orchestrationProtocol: "1" } }],
    ["the protocol twice", { search: "orchestrationProtocol=2&orchestrationProtocol=1" }],
    ["the protocol second", { search: "orchestrationProtocol=1&orchestrationProtocol=2" }],
    ["a protocol before the transport", { query: {}, headers: REMOTE, settings: PRIVATE }],
    ["a public transport", { headers: REMOTE, settings: PRIVATE }],
    ["a tunnel", { headers: { "cf-ray": "1" }, settings: PRIVATE }],
    ["a private transport", { headers: { "x-forwarded-for": "100.101.1.2" }, settings: PRIVATE }],
    [
      "a transport before encryption",
      { query: { ...PROTOCOL, e2ee: "1" }, headers: REMOTE, settings: PRIVATE },
    ],
    ["encryption that is off", { query: { ...PROTOCOL, e2ee: "1" } }],
    ["encryption by another value", { query: { ...PROTOCOL, e2ee: "true" } }],
    ["encryption that is required", { headers: REMOTE, settings: REQUIRED }],
    ["encryption required on this machine", { settings: REQUIRED }],
    [
      "encryption that is preferred",
      {
        query: { ...PROTOCOL, wsTicket: "<ticket>" },
        headers: REMOTE,
        settings: { e2eeMode: "prefer" },
      },
    ],
    ["no credential", {}],
    ["a credential from another site", { headers: { origin: "https://elsewhere.example" } }],
    ["a made-up ticket", { query: { ...PROTOCOL, wsTicket: "made-up" } }],
    ["a media ticket", { query: { ...PROTOCOL, wsTicket: "<media ticket>" } }],
    ["a ticket for any use", { query: { ...PROTOCOL, wsTicket: "<ticket for any use>" } }],
    ["a revoked ticket", { query: { ...PROTOCOL, wsTicket: "<revoked ticket>" } }],
    [
      "a made-up ticket beside a token",
      {
        query: { ...PROTOCOL, wsTicket: "made-up" },
        headers: { authorization: "Bearer <token>" },
      },
    ],
    ["a made-up token", { headers: { authorization: "Bearer made-up" } }],
    ["a revoked token", { headers: { authorization: "Bearer <revoked token>" } }],
    ["a token for DPoP", { headers: { authorization: "DPoP <token>" } }],
    ["a made-up cookie", { headers: { cookie: "t3_session=made-up" } }],
    ["a ticket", { query: { ...PROTOCOL, wsTicket: "<ticket>" } }],
    [
      "a ticket from another site",
      {
        query: { ...PROTOCOL, wsTicket: "<ticket>" },
        headers: { origin: "https://elsewhere.example" },
      },
    ],
    ["a token", { headers: { authorization: "Bearer <token>" } }],
    [
      "an empty ticket beside a token",
      { query: { ...PROTOCOL, wsTicket: " " }, headers: { authorization: "Bearer <token>" } },
    ],
    [
      "subprotocols",
      {
        query: { ...PROTOCOL, wsTicket: "<ticket>" },
        headers: { "sec-websocket-protocol": "first, second" },
      },
    ],
  ];
  const OFF = { e2eeMode: "off", remoteTransportPolicy: "any" };
  recorded.upgrades = [];
  for (const [name, { search, query, headers = {}, settings = {} }] of upgrades) {
    await setSettings({ ...OFF, ...settings });
    const asked = search ?? query ?? PROTOCOL;
    const { answer, socket } = await upgrade(
      typeof asked === "string" ? asked : await filled(asked),
      await filled(headers),
    );
    socket?.destroy();
    recorded.upgrades.push({
      name,
      search: typeof asked === "string" ? asked : new URLSearchParams(asked).toString(),
      headers,
      settings,
      answer,
    });
  }
  await setSettings(OFF);

  /** A socket on the wire: what comes and how it ends, with each frame as it was. */
  const wire = async (own, query = {}) => {
    const { answer, socket, head } = await upgrade({
      ...PROTOCOL,
      wsTicket: await auth.ticketFor(bearer(own)),
      ...query,
    });
    if (socket === undefined) throw new Error(`No socket: ${JSON.stringify(answer)}`);
    const frames = [];
    let rest = head;
    let close;
    const read = (data) => {
      rest = Buffer.concat([rest, data]);
      while (rest.length >= 2) {
        const short = rest[1] & 0x7f;
        const start = short === 126 ? 4 : short === 127 ? 10 : 2;
        if (rest.length < start) return;
        const length =
          short === 126
            ? rest.readUInt16BE(2)
            : short === 127
              ? Number(rest.readBigUInt64BE(2))
              : short;
        if (rest.length < start + length) return;
        const payload = rest.subarray(start, start + length);
        const opcode = rest[0] & 0x0f;
        rest = rest.subarray(start + length);
        if (opcode === 8) {
          close = {
            code: payload.length >= 2 ? payload.readUInt16BE(0) : null,
            reason: payload.subarray(2).toString(),
          };
        } else if (opcode === 1) frames.push(payload.toString());
        else throw new Error(`An unexpected frame of kind ${opcode}`);
      }
    };
    read(Buffer.alloc(0));
    socket.on("data", read);
    const ended = new Promise((resolve) => socket.on("close", resolve));
    const raw = (bytes) => socket.write(bytes);
    const send = (opcode, payload, { masked = true } = {}) => {
      const bytes = Buffer.from(payload);
      if (bytes.length > 0xffff) throw new Error("Too long for this client");
      const long = bytes.length > 125;
      const start = Buffer.from([0x80 | opcode, (masked ? 0x80 : 0) | (long ? 126 : bytes.length)]);
      const extended = Buffer.alloc(long ? 2 : 0);
      if (long) extended.writeUInt16BE(bytes.length);
      raw(Buffer.concat([start, extended, Buffer.alloc(masked ? 4 : 0), bytes]));
    };
    return {
      frames,
      raw,
      send,
      text: (value) => send(1, typeof value === "string" ? value : JSON.stringify(value)),
      /** The frames until nothing came for a moment. */
      async taken() {
        let before = -1;
        while (before !== frames.length) {
          before = frames.length;
          await sleep(400);
        }
        return frames.splice(0);
      },
      async ending() {
        await Promise.race([ended, sleep(8000)]);
        return close ?? (socket.destroyed ? "cut off" : "still open");
      },
      end: () => socket.destroy(),
    };
  };

  const request = (id, tag, payload = {}, more = {}) => ({
    _tag: "Request",
    id,
    tag,
    payload,
    headers: [],
    ...more,
  });
  const messages = [
    ["a ping", { _tag: "Ping" }],
    ["two pings", [{ _tag: "Ping" }, { _tag: "Ping" }]],
    ["no messages", []],
    ["an end, and then a ping", [{ _tag: "Eof" }, { _tag: "Ping" }]],
    ["an unknown method", request("1", "server.unheardOf")],
    ["an unknown method and a number", request(2, "server.unheardOf")],
    ["an unknown method without an answer", request("3", "a.b", {}, { isNotification: true })],
    ["a name of every object", request("4", "constructor")],
    ["no id", { _tag: "Request", tag: "server.unheardOf", payload: {}, headers: [] }],
    ["no kind", {}],
    ["an unknown kind", { _tag: "Nothing" }],
    ["an acknowledgement of nothing", { _tag: "Ack", requestId: "9" }],
    ["an interruption of nothing", { _tag: "Interrupt", requestId: "9" }],
    ["a missing scope", request("5", "server.getProcessDiagnostics")],
    ["a payload that is not valid", request("6", "orchestration.getThreadTitles")],
    ["no scope for it either", request("7", "projects.readFile")],
    ["no JSON", "{"],
  ];
  const session = await wire(reader);
  recorded.messages = [];
  for (const [name, message] of messages) {
    session.text(message);
    const answers = (await session.taken()).map((frame) => JSON.parse(frame));
    recorded.messages.push({ name, message, answers });
  }
  session.send(2, '\ufeff{"_tag":"Ping"}');
  recorded.binary = await session.taken();
  session.end();

  const parts = await wire(reader, { frameParts: "1" });
  // The client here sends at most 64 KiB, and the answer is a little longer than the question.
  parts.text(request("1", "x".repeat(60_000)));
  recorded.parts = (await parts.taken()).map((frame) => ({
    held: frame.startsWith("\u001e"),
    bytes: Buffer.byteLength(frame),
  }));
  parts.end();

  const quiet = await wire(reader);
  const opened = Date.now();
  const beats = [];
  while (beats.length < 2) {
    await sleep(50);
    for (const frame of quiet.frames.splice(0)) {
      beats.push({ frame, seconds: Math.round((Date.now() - opened) / 1000) });
    }
  }
  recorded.heartbeat = beats;
  quiet.end();

  const state = async () => {
    await sleep(300);
    const { connected, lastConnectedAt } = await sessionOf("Counted");
    return { connected, everConnected: typeof lastConnectedAt === "string" };
  };
  const counted = await auth.pair("Counted");
  recorded.connected = [["paired", await state()]];
  const first = await wire(counted);
  recorded.connected.push(["one socket", await state()]);
  const second = await wire(counted);
  first.end();
  recorded.connected.push(["one of two sockets left", await state()]);
  second.end();
  recorded.connected.push(["none left", await state()]);

  const ending = async (act, own = reader) => {
    const socket = await wire(own);
    await act(socket);
    return socket.ending();
  };
  const closing = (code) => {
    const payload = Buffer.alloc(2);
    payload.writeUInt16BE(code);
    return payload;
  };
  const tooLong = Buffer.alloc(14);
  tooLong.set([0x81, 0x80 | 127]);
  tooLong.writeBigUInt64BE(BigInt(100 * 1024 * 1024 + 1), 2);
  const asLongAsAllowed = Buffer.from(tooLong);
  asLongAsAllowed.writeBigUInt64BE(BigInt(100 * 1024 * 1024), 2);
  recorded.endings = {
    "the client closes": await ending((socket) => socket.send(8, closing(1000))),
    "the client closes with its own code": await ending((socket) => socket.send(8, closing(4001))),
    "the client closes without a code": await ending((socket) => socket.send(8, "")),
    "text that is no UTF-8": await ending((socket) => socket.send(1, Buffer.from([0xff]))),
    "a frame that is not masked": await ending((socket) => socket.send(1, "{}", { masked: false })),
    "a frame that is too long": await ending((socket) => socket.raw(tooLong)),
    "a frame as long as allowed": await ending((socket) => socket.raw(asLongAsAllowed)),
    revoked: await ending(() => revoke("Revoked"), await auth.pair("Revoked")),
    expired: await ending(
      () => {},
      await auth.cli("session", "issue", "--ttl", "8s", "--token-only", "--label", "Expired"),
    ),
  };
} finally {
  await server.stop();
}
NodeFS.writeFileSync(NodePath.join(here, "node.json"), `${JSON.stringify(recorded, null, 2)}\n`);
