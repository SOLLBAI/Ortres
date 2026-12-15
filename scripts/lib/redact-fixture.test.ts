import { describe, expect, it } from "vite-plus/test";

import { joinFrameParts, redactFixtureLines } from "./redact-fixture.ts";

const HOME = "C:\\Users\\me";

function redactMsg(msg: unknown, home = HOME): Record<string, unknown> {
  const [line] = redactFixtureLines([JSON.stringify({ dir: "in", t: 1234, msg })], home);
  return JSON.parse(line!) as Record<string, unknown>;
}

describe("redactFixtureLines", () => {
  it("replaces the home path with either separator", () => {
    const redacted = redactMsg({
      cwd: "C:\\Users\\me\\proj",
      canonical: "C:/Users/me/x",
    });
    expect(redacted.msg).toEqual({ cwd: "<HOME>\\proj", canonical: "<HOME>/x" });
  });

  it("numbers the same UUID once and a different one next", () => {
    const id = "3f1c2b4a-5d6e-4f70-8a9b-0c1d2e3f4a5b";
    const other = "9a8b7c6d-5e4f-4a3b-2c1d-0e9f8a7b6c5d";
    const redacted = redactMsg({ first: id, again: id, different: other });
    expect(redacted.msg).toEqual({
      first: "<ID:1>",
      again: "<ID:1>",
      different: "<ID:2>",
    });
  });

  it("replaces the machine name in any case", () => {
    const [line] = redactFixtureLines(
      [
        JSON.stringify({
          dir: "out",
          t: 0,
          msg: { label: "DESKTOP-AB12", url: "http://desktop-ab12:3773" },
        }),
      ],
      HOME,
      { host: "DESKTOP-AB12" },
    );
    expect(JSON.parse(line!).msg).toEqual({ label: "<HOST>", url: "http://<HOST>:3773" });
  });

  it("replaces extra words such as a login", () => {
    const [line] = redactFixtureLines(
      [JSON.stringify({ dir: "out", t: 0, msg: { login: "Octo", url: "https://x/u/42?v=4" } })],
      HOME,
      { words: ["octo", "42"] },
    );
    expect(JSON.parse(line!).msg).toEqual({
      login: "<REDACTED>",
      url: "https://x/u/<REDACTED>?v=4",
    });
  });

  it("replaces a bearer token", () => {
    const redacted = redactMsg({ authorization: "Bearer abc.def.ghi" });
    expect(redacted.msg).toEqual({ authorization: "Bearer <TOKEN>" });
  });

  it("replaces a JWT", () => {
    const jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";
    const redacted = redactMsg({ token: jwt });
    expect(redacted.msg).toEqual({ token: "<TOKEN>" });
  });

  it("replaces an ISO date-time but keeps a bare date", () => {
    const redacted = redactMsg({
      startedAt: "2026-12-15T04:23:31Z",
      withMillis: "2026-12-15T04:23:31.123Z",
      day: "2026-12-15",
    });
    expect(redacted.msg).toEqual({
      startedAt: "<TIME>",
      withMillis: "<TIME>",
      day: "2026-12-15",
    });
  });

  it("zeroes the frame's relative time", () => {
    const [line] = redactFixtureLines([JSON.stringify({ dir: "out", t: 1234, msg: {} })], HOME);
    expect(line).toBe('{"dir":"out","t":0,"msg":{}}');
  });

  it("keeps numbers and key names", () => {
    const redacted = redactMsg({ count: 42, nested: { cwd: "C:\\Users\\me\\p" } });
    expect(redacted.msg).toEqual({ count: 42, nested: { cwd: "<HOME>\\p" } });
  });
});

const out = (raw: string) => JSON.stringify({ dir: "out", t: 5, raw });
const inbound = (tag: string) => JSON.stringify({ dir: "in", t: 6, msg: { _tag: tag } });

describe("joinFrameParts", () => {
  it("joins marked parts with the frame that ends them", () => {
    expect(
      joinFrameParts([out('\u001e{"_tag":'), out('\u001e"Chunk",'), out('"id":"1"}')]),
    ).toEqual([JSON.stringify({ dir: "out", t: 5, msg: { _tag: "Chunk", id: "1" } })]);
  });

  it("keeps client frames that arrive mid-run after the joined frame", () => {
    expect(
      joinFrameParts([out('\u001e{"_tag":'), inbound("Ping"), out('"Pong"}'), inbound("Ack")]),
    ).toEqual([
      JSON.stringify({ dir: "out", t: 5, msg: { _tag: "Pong" } }),
      inbound("Ping"),
      inbound("Ack"),
    ]);
  });
});
