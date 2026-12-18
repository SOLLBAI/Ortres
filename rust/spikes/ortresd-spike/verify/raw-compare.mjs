// Sends raw effect-rpc Request frames and records the raw reply frames.
import { readFileSync, writeFileSync } from "node:fs";

const [url, casesFile, outFile] = process.argv.slice(2);
const cases = JSON.parse(readFileSync(casesFile, "utf8"));
const extra = [
  { _tag: "Ping" },
  { _tag: "Request", id: "900", tag: "server.probe", payload: {}, headers: [] },
  { _tag: "Request", id: "901", tag: "no.such.method", payload: {}, headers: [] },
  { _tag: "Request", id: "902", tag: "projects.listEntries", payload: { cwd: "  " }, headers: [] },
];
const ws = new WebSocket(url);
const frames = [];
let pending = cases.length + extra.length;
const timer = setTimeout(() => finish("timeout"), 20000);
function finish(why) {
  clearTimeout(timer);
  writeFileSync(outFile, `${JSON.stringify(frames, null, 1)}\n`);
  console.log(`${why}: ${frames.length} frames`);
  ws.close();
  process.exit(0);
}
ws.onmessage = (event) => {
  const msg = JSON.parse(event.data);
  for (const m of Array.isArray(msg) ? msg : [msg]) {
    frames.push(m);
    if (m._tag === "Exit" || m._tag === "Pong" || m._tag === "Defect") pending -= 1;
  }
  if (pending === 0) finish("done");
};
ws.onerror = (e) => {
  console.log("error", e.message ?? e.type);
  finish("error");
};
ws.onopen = () => {
  cases.forEach((payload, i) =>
    ws.send(JSON.stringify({ _tag: "Request", id: String(i), tag: "projects.listEntries", payload, headers: [] })),
  );
  for (const m of extra) ws.send(JSON.stringify(m));
};
