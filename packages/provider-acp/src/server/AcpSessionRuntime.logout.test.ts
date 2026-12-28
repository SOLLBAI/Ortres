import { describe, expect, it } from "@effect/vitest";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as AcpSessionRuntime from "./AcpSessionRuntime.ts";

const V1 = { protocolVersion: 1, agentCapabilities: { auth: { logout: {} } } };
const V2 = {
  protocolVersion: 2,
  info: { name: "agent", version: "1.0.0" },
  capabilities: {},
  authMethods: [{ type: "agent", methodId: "login", name: "Login" }],
};

/** An agent that knows only the sign-out method of its own protocol version. */
const agent = (initializeResult: object, logoutMethod: string) => String.raw`
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (method === "initialize") send({ id, result: ${JSON.stringify(initializeResult)} });
  else if (method === ${JSON.stringify(logoutMethod)}) send({ id, result: {} });
  else if (id !== undefined) send({ id, error: { code: -32601, message: "No method " + method } });
});
`;

describe("AcpSessionRuntime logout", () => {
  it.live.each([
    { version: "v1", initializeResult: V1, logoutMethod: "logout" },
    { version: "v2", initializeResult: V2, logoutMethod: "auth/logout" },
  ])("signs a $version agent out with $logoutMethod", ({ initializeResult, logoutMethod }) =>
    Effect.scoped(
      Effect.gen(function* () {
        const context = yield* Layer.build(
          AcpSessionRuntime.layer({
            spawn: {
              command: process.execPath,
              args: ["-e", agent(initializeResult, logoutMethod)],
            },
            cwd: process.cwd(),
            clientInfo: { name: "t3-code-test", version: "0.0.0" },
          }).pipe(Layer.provide(Layer.merge(NodeServices.layer, SecureRandom.layerWebCrypto))),
        );
        const runtime = yield* Effect.service(AcpSessionRuntime.AcpSessionRuntime).pipe(
          Effect.provide(context),
        );
        expect(yield* runtime.logout).toEqual({});
      }),
    ),
  );
});
