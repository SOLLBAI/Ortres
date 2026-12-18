// Runs Node's real parseCodexLine (one CodexScanState per scenario) and readTranscriptRecords
// (with codexUsageFormat) on the synthetic rollouts of scenario.json, written to a fresh temp
// directory (fake ids only; no real rollout is read).
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json > node.ndjson
import { mkdtempSync, readFileSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
const src = process.env.ORTRES_SRC;
const reader = await import(src + "usage/usageTranscriptReader.ts");
const codex = await import(src + "provider/Drivers/codexUsage.ts");
const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = (value: unknown) => console.log(JSON.stringify(value));
for (const [name, lines] of Object.entries(scenario.scenarios) as [string, string[]][]) {
  const state = codex.initialCodexScanState();
  const records = lines.map((line) => codex.parseCodexLine(line, state));
  out({ step: "lines", name, records, malformedRecords: state.malformedRecordTimestamps ?? [] });
}
const root = mkdtempSync(join(tmpdir(), "ortres-codex-usage-rec-"));
for (const [path, content] of Object.entries(scenario.files) as [string, string][]) {
  writeFileSync(join(root, path), content);
  const result = await reader.readTranscriptRecords(join(root, path), codex.codexUsageFormat);
  // The encoded scan state is Rust's own business; only what UsageService reads is compared.
  out({
    step: "read",
    path,
    result: result && {
      records: result.records,
      tailRecords: result.tailRecords,
      malformedRecords: result.malformedRecords,
      resumeOffset: result.position.resumeOffset,
      guardLength: result.position.guardLength,
      guardHash: result.position.guardHash,
    },
  });
}
rmSync(root, { recursive: true, force: true });
