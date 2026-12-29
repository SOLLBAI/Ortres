// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records the encrypted channel with fixed keys and randomness, for ortresd's port.
import * as NodeFS from "node:fs";

import { ed25519, x25519 } from "@noble/curves/ed25519.js";
import { hkdf } from "@noble/hashes/hkdf.js";
import { sha256 } from "@noble/hashes/sha2.js";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Aead from "effect/crypto/Aead";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Socket from "effect/socket/Socket";

import {
  encodeIdentityKey,
  identityFingerprint,
  identityPublicKeyFromSeed,
  wrapClientSocketWithE2ee,
  wrapServerSocketWithE2ee,
} from "../src/socketE2ee.ts";

const [output] = process.argv.slice(2);
if (output === undefined) throw new Error("Usage: rust-socket-e2ee-golden.ts <output.json>");

type Frame = Uint8Array | string;

const hex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex");
const fromHex = (text: string) => Uint8Array.from(Buffer.from(text, "hex"));
/** 32 bytes that differ from each other and from those of every other `seed`. */
const bytes = (seed: number) => sha256(Uint8Array.of(seed));
const encodeFrame = (frame: Frame) =>
  typeof frame === "string" ? { text: frame } : { binary: hex(frame) };

const IDENTITY_SEED = bytes(0);
const SERVER_RANDOM = { privateKey: bytes(1), nonce: bytes(2) };
const CLIENT_RANDOM = { privateKey: bytes(3), nonce: bytes(4) };

const layerCrypto = (random: { readonly privateKey: Uint8Array; readonly nonce: Uint8Array }) => {
  const draws = [random.privateKey, random.nonce];
  return Aead.layerWebCrypto.pipe(
    Layer.provideMerge(
      Layer.succeed(
        SecureRandom.SecureRandom,
        SecureRandom.make((size) => {
          const draw = draws.shift();
          if (draw?.length !== size) throw new Error("An unexpected draw of random bytes");
          return Uint8Array.from(draw);
        }),
      ),
    ),
  );
};

const makeSocket = (
  pull: Effect.Effect<readonly [Frame], Socket.SocketError>,
  write: (frame: Frame) => Effect.Effect<unknown>,
): Socket.Socket =>
  Socket.make({
    reader: Effect.succeed({ upgrade: Socket.SocketUpgradeError.unsupported, pull }),
    writer: Effect.succeed({
      write: (chunk) => Effect.asVoid(write(chunk as Frame)),
      writeAll: (chunks) =>
        Effect.forEach(chunks, (chunk) => write(chunk as Frame), { discard: true }),
    }),
  });

/** What ended a socket: the detail of a protocol error, or the kind of any other. */
const describeEnd = (exit: Exit.Exit<unknown, unknown>): string => {
  if (Exit.isSuccess(exit)) return "still open";
  const error = Cause.squash(exit.cause) as {
    readonly reason?: { readonly _tag: string; readonly cause?: unknown };
  };
  const cause = (error.reason?.cause ?? error) as {
    readonly detail?: string;
    readonly reason?: { readonly _tag?: string };
  };
  const kinds = [error.reason?._tag, cause.reason?._tag];
  if (kinds.includes("SocketCloseError")) return "the client closed";
  return cause.detail ?? cause.reason?._tag ?? "defect";
};

/** The real server, fed `frames` one after the other. It writes `answers` once it may. */
const serve = Effect.fn("golden.serve")(function* (
  environmentId: string,
  frames: ReadonlyArray<Frame>,
  answers: ReadonlyArray<string> = [],
) {
  const left = [...frames];
  const written: Array<Frame> = [];
  const received: Array<string> = [];
  const socket = makeSocket(
    Effect.suspend(() => {
      const frame = left.shift();
      return frame === undefined
        ? Effect.fail(
            new Socket.SocketError({ reason: new Socket.SocketCloseError({ code: 1000 }) }),
          )
        : Effect.succeed([frame] as const);
    }),
    (frame) => Effect.sync(() => written.push(frame)),
  );
  const exit = yield* Effect.gen(function* () {
    const wrapped = yield* wrapServerSocketWithE2ee(socket, {
      environmentId,
      identitySeed: IDENTITY_SEED,
    });
    const reader = yield* wrapped.reader;
    const writer = yield* wrapped.writer;
    yield* Effect.forEach(answers, (answer) => writer.write(answer), { discard: true });
    while (true) received.push(...(yield* reader.pull).map(String));
  }).pipe(Effect.scoped, Effect.provide(layerCrypto(SERVER_RANDOM)), Effect.exit);
  return { written: written.map(encodeFrame), received, end: describeEnd(exit) };
});

/** What the real client writes to the real server, and what each of them reads. */
const converse = Effect.fn("golden.converse")(function* (
  environmentId: string,
  fromClient: ReadonlyArray<Frame>,
  fromServer: ReadonlyArray<string>,
) {
  const toServer = yield* Queue.unbounded<Frame>();
  const toClient = yield* Queue.unbounded<Frame>();
  const frames: Array<Frame> = [];
  const serving = Effect.gen(function* () {
    const wrapped = yield* wrapServerSocketWithE2ee(
      makeSocket(
        Effect.map(Queue.take(toServer), (frame) => [frame] as const),
        (frame) => Queue.offer(toClient, frame),
      ),
      { environmentId, identitySeed: IDENTITY_SEED },
    );
    yield* wrapped.reader;
    const writer = yield* wrapped.writer;
    yield* Effect.forEach(fromServer, (text) => writer.write(text), { discard: true });
  }).pipe(Effect.scoped, Effect.provide(layerCrypto(SERVER_RANDOM)));
  const asking = Effect.gen(function* () {
    const wrapped = yield* wrapClientSocketWithE2ee(
      makeSocket(
        Effect.map(Queue.take(toClient), (frame) => [frame] as const),
        (frame) => {
          frames.push(frame);
          return Queue.offer(toServer, frame);
        },
      ),
      { environmentId, expectedServerIdentityKey: identityPublicKeyFromSeed(IDENTITY_SEED) },
    );
    const reader = yield* wrapped.reader;
    const writer = yield* wrapped.writer;
    yield* Effect.forEach(fromClient, (frame) => writer.write(frame), { discard: true });
    const read: Array<string> = [];
    while (read.length < fromServer.length) read.push(...(yield* reader.pull).map(String));
    return read;
  }).pipe(Effect.scoped, Effect.provide(layerCrypto(CLIENT_RANDOM)));
  const [, read] = yield* Effect.all([serving, asking], { concurrency: "unbounded" });
  if (JSON.stringify(read) !== JSON.stringify(fromServer)) {
    throw new Error("The client did not read what the server wrote");
  }
  return frames as Array<Uint8Array>;
});

const ENVIRONMENT_ID = "environment-golden";
const utf8 = (text: string) => new TextEncoder().encode(text);

const sessions = Effect.gen(function* () {
  const texts: ReadonlyArray<Frame> = [
    '{"_tag":"Ping"}',
    "",
    "Chào bạn 🎉",
    "x".repeat(1000),
    // Not text: what a decoder that never fails makes of it.
    Uint8Array.of(0xef, 0xbb, 0xbf, 0x7b, 0x7d),
    Uint8Array.of(0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 0x41),
    Uint8Array.of(0x61, 0xff, 0xe2, 0x82, 0x62, 0xf0, 0x9f, 0x8e, 0xed, 0xa0, 0x80),
  ];
  const answers = ['{"_tag":"Pong"}', "", "Tạm biệt 👋", "y".repeat(1000)];
  const recorded = [];
  for (const environmentId of [ENVIRONMENT_ID, "", "môi-trường-🎉", "e".repeat(300)]) {
    const frames = yield* converse(environmentId, texts, answers);
    const served = yield* serve(environmentId, frames, answers);
    recorded.push({ environmentId, frames: frames.map(encodeFrame), answers, ...served });
  }
  return recorded;
});

/** The first two frames of a client that the real one cannot be made to act as. */
const madeUpClient = (
  publicKey: Uint8Array,
  sharedSecret: Uint8Array,
  confirmation = new Uint8Array(0),
) => {
  const identity = identityPublicKeyFromSeed(IDENTITY_SEED);
  const transcript = sha256(
    Buffer.concat([
      utf8("m3code-e2ee-v1"),
      Uint8Array.of(0, ENVIRONMENT_ID.length),
      utf8(ENVIRONMENT_ID),
      publicKey,
      CLIENT_RANDOM.nonce,
      x25519.getPublicKey(SERVER_RANDOM.privateKey),
      SERVER_RANDOM.nonce,
      identity,
    ]),
  );
  const key = hkdf(sha256, sharedSecret, transcript, utf8("m3code-e2ee-v1-c2s"), 32);
  const aad = Uint8Array.of(1, 1, 0, 0, 0, 0, 0, 0, 0, 0);
  const { encrypt } = Aead.xchacha20Poly1305.implementation!;
  const sealed = encrypt(key, new Uint8Array(24), confirmation, aad);
  return [
    Uint8Array.from([0xc1, 1, ...publicKey, ...CLIENT_RANDOM.nonce]),
    Uint8Array.from([1, 0, 0, 0, 0, 0, 0, 0, 0, ...sealed]),
  ];
};

const changed = (frame: Uint8Array, index: number, value?: number) => {
  const copy = Uint8Array.from(frame);
  const at = index < 0 ? copy.length + index : index;
  copy[at] = value ?? copy[at]! ^ 1;
  return copy;
};

/** Points of small order, with which every private key agrees on zero. */
const SMALL_ORDER = [
  "0000000000000000000000000000000000000000000000000000000000000000",
  "0100000000000000000000000000000000000000000000000000000000000000",
  "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
  "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157",
  "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
  "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
  "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
  "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
];

const cases = Effect.gen(function* () {
  const answers = ["answer"];
  const frames = yield* converse(ENVIRONMENT_ID, ["first", "second"], answers);
  const [hello, confirm, first, second] = frames as [
    Uint8Array,
    Uint8Array,
    Uint8Array,
    Uint8Array,
  ];
  const whole = yield* serve(ENVIRONMENT_ID, frames, answers);
  const answer = fromHex((whole.written[1] as { readonly binary: string }).binary);
  const otherEnvironment = yield* converse("another-environment", ["first"], []);

  const clientPublic = x25519.getPublicKey(CLIENT_RANDOM.privateKey);
  const serverPublic = x25519.getPublicKey(SERVER_RANDOM.privateKey);
  const sharedSecret = x25519.getSharedSecret(SERVER_RANDOM.privateKey, clientPublic);
  const highBit = changed(clientPublic, 31, clientPublic[31]! | 0x80);
  // 9 + p: the base point, whose agreement with a private key is that key's public one.
  const unreduced = fromHex("f6ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f");

  const handshake: Record<string, ReadonlyArray<Frame>> = {
    "nothing at all": [],
    "hello: text": ["hello"],
    "hello: text of the right length": ["\u0001".repeat(66)],
    "hello: empty": [new Uint8Array(0)],
    "hello: one byte short": [hello.slice(0, -1)],
    "hello: one byte long": [Uint8Array.from([...hello, 0])],
    "hello: another type": [changed(hello, 0, 0xc2)],
    "hello: another version": [changed(hello, 1, 2)],
    "hello: a record": [confirm],
    "hello: only": [hello],
    ...Object.fromEntries(
      SMALL_ORDER.map((point) => [
        `hello: small order ${point}`,
        [Uint8Array.from([0xc1, 1, ...fromHex(point), ...CLIENT_RANDOM.nonce]), confirm],
      ]),
    ),
    "hello: the unused bit of the key": madeUpClient(highBit, sharedSecret),
    "hello: a key that is not reduced": madeUpClient(unreduced, serverPublic),
    "hello: another nonce than was agreed on": [changed(hello, -1), confirm],
    "hello: another key than was agreed on": [changed(hello, 2), confirm],
    "confirm: text": [hello, "confirm"],
    "confirm: empty frame": [hello, new Uint8Array(0)],
    "confirm: hello again": [hello, hello],
    "confirm: one byte short": [hello, confirm.slice(0, -1)],
    "confirm: another version": [hello, changed(confirm, 0, 2)],
    "confirm: another counter": [hello, changed(confirm, 8, 1)],
    "confirm: another tag": [hello, changed(confirm, -1)],
    "confirm: for another environment": [hello, otherEnvironment[1]!],
    "confirm: left out": [hello, first],
    "confirm: not empty": madeUpClient(clientPublic, sharedSecret, utf8("{}")),
  };
  const records: Record<string, ReadonlyArray<Frame>> = {
    "in order": [first, second],
    text: ['{"_tag":"Ping"}'],
    "text after a record": [first, "second"],
    "empty frame": [new Uint8Array(0)],
    "one byte too short for a tag": [first.slice(0, 24)],
    "cut short": [first.slice(0, -1)],
    "one byte more": [Uint8Array.from([...first, 0])],
    "another version": [changed(first, 0, 2)],
    "another ciphertext": [changed(first, 9)],
    "another tag": [changed(first, -1)],
    "the tag alone": [Uint8Array.from([...first.slice(0, 9), ...first.slice(-16)])],
    "the same one again": [first, first],
    "the confirmation again": [confirm],
    "the second one first": [second, first],
    "the second one numbered as the first": [changed(second, 8, 1)],
    "the first one numbered as the second": [first, changed(first, 8, 2)],
    "the highest counter": [Uint8Array.from([1, ...Array(8).fill(255), ...first.slice(9)])],
    // Told apart from 1 only by the highest byte.
    "a counter with a high byte": [changed(first, 1, 1)],
    "what the server wrote": [answer],
    "what the server wrote, numbered as the first": [changed(answer, 8, 1)],
    "good after bad": [changed(first, -1), first, second],
    "of another environment": [otherEnvironment[2]!],
  };
  const recorded = [];
  for (const [name, sent] of Object.entries(handshake)) {
    recorded.push({
      name,
      frames: sent.map(encodeFrame),
      ...(yield* serve(ENVIRONMENT_ID, sent, answers)),
    });
  }
  for (const [name, sent] of Object.entries(records)) {
    const all = [hello, confirm, ...sent];
    recorded.push({
      name: `record: ${name}`,
      frames: all.map(encodeFrame),
      ...(yield* serve(ENVIRONMENT_ID, all, answers)),
    });
  }
  return recorded;
});

const longId = Effect.gen(function* () {
  const hello = Uint8Array.from([
    0xc1,
    1,
    ...x25519.getPublicKey(CLIENT_RANDOM.privateKey),
    ...CLIENT_RANDOM.nonce,
  ]);
  const longest = yield* serve("e".repeat(0xffff), [hello]);
  const tooLong = yield* serve("e".repeat(0x1_0000), [hello]);
  const [frame] = longest.written as ReadonlyArray<{ readonly binary: string }>;
  return {
    hello: hex(hello),
    longest: { end: longest.end, sha256: hex(sha256(fromHex(frame!.binary))) },
    tooLong: { end: tooLong.end, written: tooLong.written.length },
  };
});

const publicKey = ed25519.getPublicKey(IDENTITY_SEED);
const golden = await Effect.runPromise(
  Effect.gen(function* () {
    return {
      identity: {
        seed: hex(IDENTITY_SEED),
        publicKey: hex(publicKey),
        encoded: encodeIdentityKey(publicKey),
        fingerprint: identityFingerprint(publicKey),
      },
      environmentId: ENVIRONMENT_ID,
      serverPrivateKey: hex(SERVER_RANDOM.privateKey),
      serverNonce: hex(SERVER_RANDOM.nonce),
      sessions: yield* sessions,
      cases: yield* cases,
      longId: yield* longId,
    };
  }),
);
NodeFS.writeFileSync(output, `${JSON.stringify(golden, null, 1)}\n`);
for (const { name, end, received, written } of golden.cases) {
  console.log(`${name}: ${end} (read ${received.length}, wrote ${written.length})`);
}
console.log(golden.longId.longest.end, "/", golden.longId.tooLong);
