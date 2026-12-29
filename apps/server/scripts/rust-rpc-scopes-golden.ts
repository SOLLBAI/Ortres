// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records the scopes the real authorization asks for, for the Rust port.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import {
  type AuthEnvironmentScope,
  EnvironmentAuthorizationError,
  ORCHESTRATION_V2_WS_METHODS,
  OrchestrationV2Command,
  RpcScopeAuthorization,
  WsRpcGroup,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Result from "effect/Result";
import * as Schema from "effect/Schema";

import * as RpcAuthorization from "../src/auth/RpcAuthorization.ts";

const [fixture] = process.argv.slice(2);
if (fixture === undefined) throw new Error("Name the fixture folder.");
const isAuthorizationError = Schema.is(EnvironmentAuthorizationError);

/**
 * The middleware names the first scope a caller lacks, so granting each one it names until it
 * lets the call through gives the whole list in its order.
 */
const scopesFor = (method: string, payload: unknown): ReadonlyArray<string> => {
  const rpc = WsRpcGroup.requests.get(method as never) as never;
  const granted: Array<AuthEnvironmentScope> = [];
  for (;;) {
    const answer = Effect.gen(function* () {
      const services = yield* Layer.build(RpcAuthorization.layer(granted));
      const authorize = Context.get(services, RpcScopeAuthorization);
      return yield* authorize(Effect.void as never, { rpc, payload } as never);
    }).pipe(Effect.scoped, Effect.result, Effect.runSync as never) as Result.Result<
      unknown,
      unknown
    >;
    if (Result.isSuccess(answer)) return granted;
    if (!isAuthorizationError(answer.failure)) throw answer.failure;
    const missing = answer.failure.requiredPermission as AuthEnvironmentScope;
    if (granted.includes(missing)) throw new Error(`${method} asks for ${missing} twice.`);
    granted.push(missing);
  }
};

const read = (name: string) =>
  JSON.parse(NodeFS.readFileSync(NodePath.join(fixture, name), "utf8"));
const cases: ReadonlyArray<{ method: string; payload: unknown }> = read("cases.json");
const answers: Array<ReadonlyArray<string> | null> = [];
for (const { method, payload } of cases) {
  const rpc = WsRpcGroup.requests.get(method as never) as unknown as {
    readonly payloadSchema: Schema.Codec<unknown, unknown>;
  };
  // As the RPC server does before the middleware runs.
  const decoded = Schema.decodeUnknownExit(Schema.toCodecJson(rpc.payloadSchema))(payload);
  answers.push(Exit.isSuccess(decoded) ? scopesFor(method, decoded.value) : null);
}
const commands = Object.fromEntries(
  OrchestrationV2Command.members
    .map((member) => member.fields.type.literal)
    .toSorted()
    .map((type) => [
      type,
      scopesFor(ORCHESTRATION_V2_WS_METHODS.dispatchCommand, {
        type,
        text: "hello",
        task: "hello",
        attachments: [],
      }),
    ]),
);
NodeFS.writeFileSync(
  NodePath.join(fixture, "node.json"),
  `${JSON.stringify({ answers, commands }, null, 1)}\n`,
);
