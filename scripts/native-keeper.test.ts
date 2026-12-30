// @effect-diagnostics nodeBuiltinImport:off -- the code under test starts plain programs.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { afterEach, beforeEach, expect, it } from "vite-plus/test";

import { isListening, isSignedIn, servesWebApp, signIn, startKeeper } from "./lib/native-keeper.ts";

/** A keeper with the server in it. With `refuses` it says so and waits for its owner. */
const FAKE = `
const crypto = require("node:crypto");
const http = require("node:http");
const [mode] = process.argv.slice(2);
const say = (event) => process.stdout.write(JSON.stringify(event) + "\\n");
let input = "";
process.stdin.on("data", (data) => {
  const isStarted = input.includes("\\n");
  input += data;
  if (isStarted || !input.includes("\\n") || mode === "silent") return;
  const { withoutNode, secrets } = JSON.parse(input);
  if (mode === "refuses") return say({ event: "failed", reason: "no" });
  const window = Math.floor(Date.now() / (12 * 60 * 60 * 1000));
  const hmac = crypto.createHmac("sha256", secrets.bootstrap);
  const credential = hmac.update("t3-desktop-bootstrap:" + window).digest("hex");
  const server = http.createServer((request, response) => {
    let body = "";
    request.on("data", (data) => (body += data)).on("end", () => {
      if (request.url === "/") return response.end("<!doctype html><html></html>");
      if (request.url === "/api/auth/session") {
        const authenticated = request.headers.authorization === "Bearer session";
        return response.end(JSON.stringify({ authenticated }));
      }
      const isRight = new URLSearchParams(body).get("subject_token") === credential;
      response.statusCode = isRight ? 200 : 401;
      response.end(JSON.stringify(isRight ? { access_token: "session" } : {}));
    });
  });
  server.listen(0, "127.0.0.1", () => {
    say({ event: "progress", message: "Starting" });
    if (withoutNode) say({ event: "ready", address: "http://127.0.0.1:" + server.address().port });
  });
}).on("end", () => process.exit(mode === "refuses" ? 0 : 7));
`;

let temp: string;
beforeEach(() => {
  temp = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "native-keeper-"));
  NodeFS.writeFileSync(NodePath.join(temp, "keeper.cjs"), FAKE);
});
afterEach(() => NodeFS.rmSync(temp, { recursive: true, force: true }));

const start = (mode: string, startTimeout = 20_000) =>
  startKeeper({
    command: [process.execPath, NodePath.join(temp, "keeper.cjs"), mode],
    folder: temp,
    home: temp,
    startTimeout,
    stopTimeout: 20_000,
  });

it("signs in to the server of a keeper, and ends both", async () => {
  const keeper = await start("serves");
  if (keeper.first.event !== "ready") throw new Error(keeper.first.reason);
  const { address } = keeper.first;
  expect(await servesWebApp(address)).toBe(true);
  expect(await isSignedIn(address)).toBe(false);
  expect(await signIn(address, "another secret")).toBe(401);
  const token = await signIn(address, keeper.secrets.bootstrap);
  expect(token).toBe("session");
  expect(await isSignedIn(address, String(token))).toBe(true);
  expect(await keeper.close()).toBe(7);
  expect(await isListening(address)).toBe(false);
});

it("gives the reason of a keeper that has no server", async () => {
  const keeper = await start("refuses");
  expect(keeper.first).toEqual({ event: "failed", reason: "no" });
  expect(await keeper.close()).toBe(0);
});

it("does not wait for ever for a keeper that says nothing", async () => {
  await expect(start("silent", 500)).rejects.toThrow("Waited too long for the server");
});
