// Records what a throwaway Node server answers to `cases.json`, on an empty home and without network.
// Run from the repository root: node rust/fixtures/golden/server.importAcpRegistrySession/record.mjs
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { answerCases, prepareAgents } from "../../../tools/scenarios/acp-import-flow.mjs";
import { startBackend } from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const repoRoot = NodePath.resolve(here, "../../../..");
const server = await startBackend({
  backend: "node",
  repoRoot,
  prepare: (tmp) => prepareAgents(tmp, repoRoot),
});
try {
  const answers = await answerCases(server, repoRoot);
  const lines = answers.map((answer) => JSON.stringify(answer));
  NodeFS.writeFileSync(NodePath.join(here, "node.ndjson"), `${lines.join("\n")}\n`);
} finally {
  await server.stop();
}
process.exit(0);
