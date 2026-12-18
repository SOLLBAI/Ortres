// Turns record.mts output into one golden per fixture: the adapter calls (inputs) and the events,
// one JSON per line, with the replay's temporary cwd replaced by "<cwd>".
import { readFileSync, writeFileSync } from "node:fs";
const [input, outDir] = process.argv.slice(2);
const by = new Map();
for (const line of readFileSync(input, "utf8").split("\n")) {
  const m = /^(\w+)\t(\{.*)$/.exec(line);
  if (!m) continue;
  const entry = JSON.parse(m[2]);
  if (entry.return !== undefined || entry.call === "ensureThread" || entry.call === "resumeThread") continue;
  if (entry.call !== undefined && entry.input?.runtimePolicy?.cwd) entry.input.runtimePolicy.cwd = "<cwd>";
  const out = entry.call !== undefined ? { call: entry.call, input: entry.input } : { event: entry };
  if (!by.has(m[1])) by.set(m[1], []);
  by.get(m[1]).push(JSON.stringify(out));
}
for (const [name, lines] of by) writeFileSync(`${outDir}/${name}.ndjson`, lines.join("\n") + "\n");
