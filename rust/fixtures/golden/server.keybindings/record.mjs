// Records `server.upsertKeybinding` and `server.removeKeybinding` from a throwaway Node server.
// Run it as `node record.mjs`, or `node record.mjs <repo>` for the packages of another checkout.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { startBackend } from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const repoRoot = NodePath.resolve(process.argv[2] ?? NodePath.resolve(here, "../../../.."));
const cases = JSON.parse(NodeFS.readFileSync(NodePath.join(here, "cases.json"), "utf8"));

const backend = await startBackend({ backend: "node", repoRoot });
try {
  const path = NodePath.join(backend.home, "userdata", "keybindings.json");
  const lines = [];
  for (const { name, file, method, payload } of cases) {
    if (file === null) NodeFS.rmSync(path, { force: true });
    else NodeFS.writeFileSync(path, file);
    const exit = await backend.client.request(method, payload);
    const line = JSON.stringify({ name, exit, file: NodeFS.readFileSync(path, "utf8") });
    lines.push(line.replaceAll(JSON.stringify(path).slice(1, -1), "<config>"));
  }
  NodeFS.writeFileSync(NodePath.join(here, "node.ndjson"), `${lines.join("\n")}\n`);
} finally {
  await backend.stop();
}
