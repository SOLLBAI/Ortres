// @effect-diagnostics nodeBuiltinImport:off
/**
 * Prints the token of an outside MCP client, as an approved sign-in or a peer link would hold it:
 * `node scripts/mint-mcp-client.ts <base-dir> <access> [link]`. Only for the throwaway servers of
 * `rust/tools/scenarios`, so it refuses a base directory outside the temporary folder.
 */
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { AuthMcpClientAccess } from "@ortres/contracts";
import * as NetService from "@ortres/shared/Net";
import * as Console from "effect/Console";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as References from "effect/References";
import * as Schema from "effect/Schema";

import * as EnvironmentAuth from "../src/auth/EnvironmentAuth.ts";
import { resolveCliAuthConfig } from "../src/cli/config.ts";
import * as ServerConfig from "../src/config.ts";

const decodeAccess = Schema.decodeUnknownEffect(AuthMcpClientAccess);

const program = Effect.gen(function* () {
  const [baseDir = "", access, kind] = process.argv.slice(2);
  // The native one also spells out a short Windows name such as RUNNER~1.
  const temporary = NodeFS.realpathSync.native(NodeOS.tmpdir()) + NodePath.sep;
  if (!NodeFS.realpathSync.native(baseDir).startsWith(temporary)) {
    return yield* Effect.die("Only for a server whose base directory is temporary.");
  }
  const config = yield* resolveCliAuthConfig(
    { baseDir: Option.some(baseDir), devUrl: Option.none() },
    Option.none(),
    { quietLogs: true },
  );
  const issue = Effect.gen(function* () {
    const auth = yield* EnvironmentAuth.EnvironmentAuth;
    return yield* auth.issueMcpClientSession({
      label: "Scenario client",
      access: yield* decodeAccess(access),
      peerLink: kind === "link",
      client: { deviceType: "bot" },
    });
  });
  const { token } = yield* issue.pipe(
    Effect.provide(EnvironmentAuth.layerRuntime.pipe(Layer.provide(ServerConfig.layer(config)))),
  );
  yield* Console.log(token);
});

program.pipe(
  Effect.provideService(References.MinimumLogLevel, "Error"),
  Effect.provide(Layer.mergeAll(NodeServices.layer, NetService.layer, NodeCrypto.layer)),
  NodeRuntime.runMain,
);
