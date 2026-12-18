// Runs Node's real listTranscriptFiles and readTranscriptRecords (with claudeUsageFormat) on the
// synthetic transcripts of scenario.json, written to a fresh temp directory (no real transcript).
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json > node.ndjson
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, appendFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, sep } from "node:path";
const src = process.env.ORTRES_SRC;
const reader = await import(src + "usage/usageTranscriptReader.ts");
const { claudeUsageFormat } = await import(src + "provider/Drivers/claudeUsage.ts");
const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const root = mkdtempSync(join(tmpdir(), "ortres-usage-rec-"));
const at = (path: string) => join(root, ...path.split("/"));
const rel = (path: string) => relative(root, path).split(sep).join("/");
for (const [path, content] of Object.entries(scenario.files)) {
  mkdirSync(dirname(at(path)), { recursive: true });
  writeFileSync(at(path), content as string);
}
const out = (value: unknown) => console.log(JSON.stringify(value));
for (const sinceMs of [0, 8.64e15]) {
  const listing = await reader.listTranscriptFiles(root, sinceMs);
  out({
    step: "list",
    sinceMs,
    walked: listing.walked.map(rel),
    files: listing.files.map((file) => ({ path: rel(file.path), size: file.size })),
    failedPaths: listing.failedPaths,
  });
}
out({ step: "list-missing", ...(await reader.listTranscriptFiles(at("nope"), 0)) });
const positions = new Map();
for (const path of Object.keys(scenario.files).filter((path) => path.endsWith(".jsonl"))) {
  const result = await reader.readTranscriptRecords(at(path), claudeUsageFormat);
  positions.set(path, result?.position);
  out({ step: "read", path, result });
}
for (const [path, text] of Object.entries(scenario.appends)) appendFileSync(at(path), text as string);
for (const [path, text] of Object.entries(scenario.rewrites)) writeFileSync(at(path), text as string);
for (const path of [...Object.keys(scenario.appends), ...Object.keys(scenario.rewrites)]) {
  const result = await reader.readTranscriptRecords(at(path), claudeUsageFormat, positions.get(path));
  out({ step: "resume", path, result });
}
out({ step: "read-missing", result: await reader.readTranscriptRecords(at("nope.jsonl"), claudeUsageFormat) });
rmSync(root, { recursive: true, force: true });
