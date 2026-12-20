import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as RpcSchema from "effect/rpc/RpcSchema";
import * as Schema from "effect/Schema";

import { WsRpcGroup } from "../src/rpc.ts";
import { ServerProviderUsageLimits } from "../src/providerUsageLimits.ts";
import { ServerProvider } from "../src/server.ts";
import { ServerSettingsError } from "../src/settings.ts";

// These documents describe the encoded wire form, so the Rust side decodes exactly what WebSocket
// clients send and receive.
const wire = (schema: Schema.Top) => Schema.toJsonSchemaDocument(Schema.toEncoded(schema));

const schemaDirectory = NodePath.resolve(import.meta.dirname, "../../../rust/schema");
const rpcDirectory = NodePath.join(schemaDirectory, "rpc");
const typesDirectory = NodePath.join(schemaDirectory, "types");

/** Named contract schemas exported standalone, for Rust ports that speak in snapshots. */
const standaloneTypes: ReadonlyArray<readonly [string, Schema.Top]> = [
  ["ServerProvider", ServerProvider],
  ["ServerProviderUsageLimits", ServerProviderUsageLimits],
  ["ServerSettingsError", ServerSettingsError],
];
const repoRoot = NodePath.resolve(import.meta.dirname, "../../..");

/** Generates every schema file in memory, so `--check` can compare without writing. */
const generate = (): Map<string, string> => {
  const files = new Map<string, string>();
  const rpcs = [...WsRpcGroup.requests.values()];

  // The Rust side reads this index instead of re-deriving method names from TypeScript.
  const methods = rpcs
    .map((rpc) => ({
      method: rpc._tag,
      stream: RpcSchema.isStreamSchema(rpc.successSchema),
    }))
    .sort((left, right) => (left.method < right.method ? -1 : left.method > right.method ? 1 : 0));
  files.set(NodePath.join(schemaDirectory, "index.json"), `${JSON.stringify(methods, null, 2)}\n`);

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
    files.set(
      NodePath.join(rpcDirectory, `${rpc._tag}.json`),
      `${JSON.stringify(document, null, 2)}\n`,
    );
  }

  for (const [name, schema] of standaloneTypes) {
    files.set(
      NodePath.join(typesDirectory, `${name}.json`),
      `${JSON.stringify(wire(schema), null, 2)}\n`,
    );
  }

  return files;
};

const relative = (path: string) => NodePath.relative(repoRoot, path).split(NodePath.sep).join("/");

if (process.argv.includes("--check")) {
  const files = generate();
  const differing: string[] = [];

  for (const [path, content] of files) {
    const onDisk = NodeFS.existsSync(path) ? NodeFS.readFileSync(path, "utf8") : null;
    if (onDisk !== content) differing.push(relative(path));
  }

  // A removed method left a stale file behind, and the set must match exactly; that is drift too.
  for (const directory of [rpcDirectory, typesDirectory]) {
    if (!NodeFS.existsSync(directory)) continue;
    for (const entry of NodeFS.readdirSync(directory, {
      recursive: true,
      withFileTypes: true,
    })) {
      if (!entry.isFile()) continue;
      const path = NodePath.join(entry.parentPath, entry.name);
      if (!files.has(path)) differing.push(relative(path));
    }
  }

  if (differing.length > 0) {
    for (const path of [...new Set(differing)].sort()) console.log(path);
    process.exit(1);
  }
  console.log("rust schema up to date");
} else {
  const files = generate();
  NodeFS.mkdirSync(schemaDirectory, { recursive: true });
  // A removed method must lose its file, so the directory is recreated on every run.
  NodeFS.rmSync(rpcDirectory, { recursive: true, force: true });
  NodeFS.mkdirSync(rpcDirectory, { recursive: true });
  NodeFS.rmSync(typesDirectory, { recursive: true, force: true });
  NodeFS.mkdirSync(typesDirectory, { recursive: true });
  for (const [path, content] of files) NodeFS.writeFileSync(path, content);
}
