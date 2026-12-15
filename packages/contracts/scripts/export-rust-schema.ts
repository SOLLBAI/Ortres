import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as RpcSchema from "effect/rpc/RpcSchema";

import { WsRpcGroup } from "../src/rpc.ts";

// The Rust side reads this index instead of re-deriving method names from TypeScript.
const methods = [...WsRpcGroup.requests.values()]
  .map((rpc) => ({
    method: rpc._tag,
    stream: RpcSchema.isStreamSchema(rpc.successSchema),
  }))
  .sort((left, right) => (left.method < right.method ? -1 : left.method > right.method ? 1 : 0));

const output = NodePath.resolve(import.meta.dirname, "../../../rust/schema/index.json");
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(methods, null, 2)}\n`);
