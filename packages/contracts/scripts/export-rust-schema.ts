import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as RpcSchema from "effect/rpc/RpcSchema";
import * as Schema from "effect/Schema";

import { WsRpcGroup } from "../src/rpc.ts";

// These documents describe the encoded wire form, so the Rust side decodes exactly what WebSocket
// clients send and receive.
const wire = (schema: Schema.Top) => Schema.toJsonSchemaDocument(Schema.toEncoded(schema));

const rpcs = [...WsRpcGroup.requests.values()];

// The Rust side reads this index instead of re-deriving method names from TypeScript.
const methods = rpcs
  .map((rpc) => ({
    method: rpc._tag,
    stream: RpcSchema.isStreamSchema(rpc.successSchema),
  }))
  .sort((left, right) => (left.method < right.method ? -1 : left.method > right.method ? 1 : 0));

const schemaDirectory = NodePath.resolve(import.meta.dirname, "../../../rust/schema");
NodeFS.mkdirSync(schemaDirectory, { recursive: true });
NodeFS.writeFileSync(
  NodePath.join(schemaDirectory, "index.json"),
  `${JSON.stringify(methods, null, 2)}\n`,
);

// A removed method must lose its file, so the directory is recreated on every run.
const rpcDirectory = NodePath.join(schemaDirectory, "rpc");
NodeFS.rmSync(rpcDirectory, { recursive: true, force: true });
NodeFS.mkdirSync(rpcDirectory, { recursive: true });

for (const rpc of rpcs) {
  const isStream = RpcSchema.isStreamSchema(rpc.successSchema);
  const document = {
    method: rpc._tag,
    stream: isStream,
    payload: wire(rpc.payloadSchema),
    // A streamed success is a wrapper: its own success and error schemas describe each chunk.
    success: wire(isStream ? rpc.successSchema.success : rpc.successSchema),
    error: wire(isStream ? rpc.successSchema.error : rpc.errorSchema),
  };
  NodeFS.writeFileSync(
    NodePath.join(rpcDirectory, `${rpc._tag}.json`),
    `${JSON.stringify(document, null, 2)}\n`,
  );
}
