// Turns record.mts output into one golden per fixture: the adapter calls (inputs) and the events,
// one JSON per line, with the replay's temporary cwd replaced by "<cwd>" everywhere.
import { readFileSync, writeFileSync } from "node:fs";
const [input, outDir] = process.argv.slice(2);
const by = new Map();
const cwds = new Map();
for (const line of readFileSync(input, "utf8").split("\n")) {
  const m = /^(\w+)\t(\{.*)$/.exec(line);
  if (!m) continue;
  const entry = JSON.parse(m[2]);
  if (entry.return !== undefined || entry.call === "ensureThread" || entry.call === "resumeThread") continue;
  if (entry.call !== undefined && entry.input?.runtimePolicy?.cwd) {
    if (!cwds.has(m[1])) cwds.set(m[1], entry.input.runtimePolicy.cwd);
    entry.input.runtimePolicy.cwd = "<cwd>";
  }
  const out = entry.call !== undefined ? { call: entry.call, input: entry.input } : { event: entry };
  if (!by.has(m[1])) by.set(m[1], []);
  by.get(m[1]).push(JSON.stringify(out));
}
// The session record and its updates carry the same temporary cwd.
for (const [name, lines] of by) {
  const cwd = cwds.get(name);
  const escaped = cwd === undefined ? undefined : JSON.stringify(cwd).slice(1, -1);
  const out = escaped === undefined ? lines : lines.map((line) => line.split(escaped).join("<cwd>"));
  writeFileSync(`${outDir}/${name}.ndjson`, out.join("\n") + "\n");
}
