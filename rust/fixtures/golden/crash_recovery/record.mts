// Records what Node's real recovery does with the threads of a server that ended. From a checkout
// with dependencies installed, run: node rust/fixtures/golden/crash_recovery/record.mts
// `--check` records again and fails if a byte differs. `--print <name>` prints one sequence.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { record } from "../orchestrator/recording.mts";
import { shorten, toText } from "../orchestrator/shorten.mts";
import { several, single } from "./sequences.mts";

const file = NodePath.join(
  NodePath.dirname(NodeURL.fileURLToPath(import.meta.url)),
  "sequences.jsonl",
);
const [mode, only] = process.argv.slice(2);

const lines: Array<unknown> = [];
const failures: Array<string> = [];
for (const [lot, sequences] of Object.entries({ single, several })) {
  for (const sequence of sequences) {
    if (mode === "--print" && sequence.name !== only) continue;
    const recorded = await record(sequence, lot).catch((error: unknown) => {
      failures.push(`${lot}: ${sequence.name}: ${error instanceof Error ? error.message : error}`);
      return [];
    });
    if (mode === "--print") console.log(JSON.stringify(recorded, null, 2));
    lines.push(...shorten(recorded));
  }
}
if (failures.length > 0) throw new Error(failures.join("\n"));
if (mode !== "--print") {
  const text = toText(lines);
  if (text.includes(process.cwd())) throw new Error("this machine's folders are in the recording");
  if (mode === "--check") {
    if (NodeFS.readFileSync(file, "utf8") !== text)
      throw new Error(`${file} is not what Node does`);
  } else NodeFS.writeFileSync(file, text);
  console.log(`${single.length + several.length} sequences, ${text.length} bytes`);
}
