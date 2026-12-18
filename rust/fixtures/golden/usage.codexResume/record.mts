// Runs Node's real readTranscriptRecords(…, codexUsageFormat, resumeFrom) on the synthetic rollouts
// of ../usage.codexTranscript/scenario.json, written to a fresh temp directory (fake ids only; no
// real rollout is read). Each `-tail` file is cut at every line end and halfway through its middle
// line: the first part is read cold, then the whole file is read resuming from that position. At
// the middle cut the variants also run: a rewritten prefix (guard mismatch), a null saved state, a
// saved state the schema rejects, and a saved state with an extra key.
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts ../usage.codexTranscript/scenario.json > node.ndjson
import { mkdtempSync, readFileSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
const src = process.env.ORTRES_SRC;
const reader = await import(src + "usage/usageTranscriptReader.ts");
const codex = await import(src + "provider/Drivers/codexUsage.ts");
const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = (value: unknown) => console.log(JSON.stringify(value));
const root = mkdtempSync(join(tmpdir(), "ortres-codex-resume-rec-"));
const shape = (result: any) =>
  result && {
    records: result.records,
    tailRecords: result.tailRecords,
    malformedRecords: result.malformedRecords,
    position: result.position,
    resumed: result.resumed,
  };
for (const [name, content] of Object.entries(scenario.files) as [string, string][]) {
  if (!name.endsWith("-tail.jsonl")) continue;
  const bytes = Buffer.from(content, "utf8");
  const cuts = new Set<number>();
  for (let index = 0; index < bytes.length; index++) {
    if (bytes[index] === 10) cuts.add(index + 1);
  }
  const ends = [...cuts];
  const middle = ends[Math.floor(ends.length / 2)]!;
  const middleEnd = bytes.indexOf(10, middle);
  const midLine = middle + Math.floor((middleEnd - middle) / 2);
  cuts.add(midLine);
  const file = join(root, name);
  for (const cut of [...cuts].sort((a, b) => a - b)) {
    writeFileSync(file, bytes.subarray(0, cut));
    const first = await reader.readTranscriptRecords(file, codex.codexUsageFormat);
    const variants: [string, any, Buffer][] = [
      ["grown", first.position, bytes],
      ["rewritten", first.position, Buffer.concat([Buffer.from("x"), bytes.subarray(1)])],
      ["null-state", { ...first.position, state: null }, bytes],
      ["bad-state", { ...first.position, state: { ...first.position.state, speed: "warp" } }, bytes],
      ["extra-key", { ...first.position, state: { ...first.position.state, extra: 1 } }, bytes],
    ];
    for (const [variant, position, full] of cut === midLine ? variants : variants.slice(0, 1)) {
      writeFileSync(file, full);
      const result = await reader.readTranscriptRecords(file, codex.codexUsageFormat, position);
      // resumeFrom is `first.position`, changed as the variant says.
      out({ name, cut, variant, ...(variant === "grown" ? { first: first.position } : {}), result: shape(result) });
    }
  }
}
rmSync(root, { recursive: true, force: true });
