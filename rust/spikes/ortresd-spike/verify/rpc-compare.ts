// Copy into packages/client-runtime and run with node there, so its imports resolve.
import { WsRpcGroup } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as RpcClient from "effect/rpc/RpcClient";
import * as RpcSerialization from "effect/rpc/RpcSerialization";
import * as Socket from "effect/socket/Socket";
import { readFileSync, writeFileSync } from "node:fs";

const [wsUrl, casesFile, outFile] = process.argv.slice(2);
const cases: Array<{ cwd: string; directoryPath?: string }> = JSON.parse(
  readFileSync(casesFile!, "utf8"),
);

const program = Effect.gen(function* () {
  const client = yield* RpcClient.make(WsRpcGroup);
  const results = [];
  for (const input of cases) {
    const exit = yield* Effect.exit(client["projects.listEntries"](input));
    results.push({
      input,
      exit: Exit.isSuccess(exit)
        ? { ok: exit.value }
        : { err: JSON.parse(JSON.stringify(exit.cause, (_k, v) => (v instanceof Error ? { ...v, message: v.message } : v))) },
    });
  }
  return results;
}).pipe(Effect.scoped);

const layer = RpcClient.layerProtocolSocket({ retryTransientErrors: false }).pipe(
  Layer.provide(Socket.layerWebSocket(wsUrl!)),
  Layer.provide(Socket.layerWebSocketConstructorGlobal),
  Layer.provide(RpcSerialization.layerJson),
);

const results = await Effect.runPromise(program.pipe(Effect.provide(layer)));
writeFileSync(outFile!, `${JSON.stringify(results, null, 1)}\n`);
console.log(`wrote ${results.length} results`);
process.exit(0);
