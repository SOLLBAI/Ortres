// Records what Node's real Orchestrator does with each sequence. From a checkout with
// dependencies installed, run: node rust/fixtures/golden/orchestrator/record.mts
// `--check` records again and fails if a byte differs. `--print <name>` prints one sequence.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { record } from "./recording.mts";
import { frame } from "./sequences/frame.mts";
import { queues } from "./sequences/queue.mts";
import { steers } from "./sequences/steer.mts";
import { delegations } from "./sequences/delegation.mts";
import { messages } from "./sequences/message.mts";
import { results } from "./sequences/results.mts";
import { stops } from "./sequences/stop.mts";
import { threads } from "./sequences/threads.mts";
import { shorten, toText } from "./shorten.mts";

const lots = {
  frame,
  threads,
  stop: stops,
  queue: queues,
  steer: steers,
  message: messages,
  results,
  delegation: delegations,
};
const file = NodePath.join(
  NodePath.dirname(NodeURL.fileURLToPath(import.meta.url)),
  "sequences.jsonl",
);
const [mode, only] = process.argv.slice(2);

const lines: Array<unknown> = [];
const failures: Array<string> = [];
const totals: Record<string, { sequences: number; commands: number }> = {};
for (const [lot, sequences] of Object.entries(lots)) {
  for (const sequence of sequences) {
    if (mode === "--print" && sequence.name !== only) continue;
    const recorded = await record(sequence, lot).catch((error: unknown) => {
      failures.push(`${lot}: ${sequence.name}: ${error instanceof Error ? error.message : error}`);
      return [];
    });
    if (mode === "--print") console.log(JSON.stringify(recorded, null, 2));
    lines.push(...shorten(recorded));
    const total = (totals[lot] ??= { sequences: 0, commands: 0 });
    total.sequences += 1;
    total.commands += recorded.filter((line) => line.op === "dispatch").length;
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
  console.table(totals);
  console.log(`${text.length} bytes`);
}
