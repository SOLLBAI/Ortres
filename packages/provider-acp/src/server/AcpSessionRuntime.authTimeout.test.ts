import { describe, expect, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as AcpSessionRuntime from "./AcpSessionRuntime.ts";

// An agent that is not signed in, like Kilo without `kilo auth login`: session/new asks to sign
// in, and authenticate never answers because the login waits in a terminal no one sees.
const AGENT = String.raw`
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
let buffer = "";
process.stdin.on("data", (data) => {
  buffer += data;
  let index;
  while ((index = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (!line.trim()) continue;
    const { id, method } = JSON.parse(line);
    if (method === "initialize") {
      send({ id, result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [
        { id: "kilo-login", name: "Login with Kilo", description: "Run kilo auth login in the terminal" },
      ] } });
    } else if (method === "session/new") {
      send({ id, error: { code: -32000, message: "Authentication required" } });
    } else if (method === "authenticate") {
      // Never answers.
    } else if (id !== undefined) {
      send({ id, error: { code: -32601, message: "Method not found" } });
    }
  }
});
`;

describe("AcpSessionRuntime sign-in", () => {
  it.live("gives up on a sign-in that never finishes and says how to sign in", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const context = yield* Layer.build(
          AcpSessionRuntime.layer({
            spawn: { command: process.execPath, args: ["-e", AGENT] },
            cwd: process.cwd(),
            clientInfo: { name: "t3-code-test", version: "0.0.0" },
            startupTimeout: "300 millis",
          }).pipe(Layer.provide(Layer.merge(NodeServices.layer, SecureRandom.layerWebCrypto))),
        );
        const runtime = yield* Effect.service(AcpSessionRuntime.AcpSessionRuntime).pipe(
          Effect.provide(context),
        );
        const exit = yield* Effect.exit(runtime.start());
        expect(Exit.isFailure(exit)).toBe(true);
        const text = JSON.stringify(exit);
        // ortresd gives up in the same words: server_acp_session_runtime/start_tests.rs.
        expect(text).toContain(
          "did not finish within 300ms. Run kilo auth login in the terminal, then try again.",
        );
      }),
    ),
  );
});
