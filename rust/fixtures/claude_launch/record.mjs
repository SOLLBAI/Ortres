// Records what @anthropic-ai/claude-agent-sdk query() spawns and the initialize request it writes.
// Usage: node record.mjs <sdk.mjs file URL> <scenarios.json> <out.ndjson>
import { readFileSync, writeFileSync } from "node:fs";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";

const [sdkUrl, scenariosPath, outPath] = process.argv.slice(2);
const { query } = await import(sdkUrl);
const scenarios = JSON.parse(readFileSync(scenariosPath, "utf8"));
const noop = async () => ({});
const lines = [];

function revive(options) {
  const out = { ...options };
  if (out.canUseTool === true) out.canUseTool = async () => ({ behavior: "allow" });
  if (out.onUserDialog === true) out.onUserDialog = async () => ({});
  if (out.hooks !== undefined) {
    out.hooks = Object.fromEntries(
      Object.entries(out.hooks).map(([event, groups]) => [
        event,
        groups.map(({ hookCount, ...group }) => ({
          ...group,
          hooks: Array.from({ length: hookCount }, () => noop),
        })),
      ]),
    );
  }
  return out;
}

for (const scenario of scenarios) {
  const captured = await new Promise((resolve, reject) => {
    let spawn;
    const timer = setTimeout(() => reject(new Error(`no initialize for ${scenario.name}`)), 5000);
    const prompt = (async function* () {
      await new Promise(() => {});
    })();
    let q;
    try {
      q = query({
        prompt,
        options: {
          ...revive(scenario.options),
          spawnClaudeCodeProcess(spawnOptions) {
            spawn = spawnOptions;
            const child = new EventEmitter();
            child.stdin = new PassThrough();
            child.stdout = new PassThrough();
            child.stderr = new PassThrough();
            child.killed = false;
            child.exitCode = null;
            child.signalCode = null;
            child.kill = () => true;
            let buffer = "";
            child.stdin.on("data", (chunk) => {
              buffer += chunk.toString("utf8");
              const newline = buffer.indexOf("\n");
              if (newline < 0) return;
              clearTimeout(timer);
              const frame = JSON.parse(buffer.slice(0, newline));
              resolve({ spawn, frame, raw: buffer.slice(0, newline) });
            });
            return child;
          },
        },
      });
    } catch (error) {
      clearTimeout(timer);
      resolve({ error: String(error?.message ?? error) });
      return;
    }
  });
  if (captured.error !== undefined) {
    lines.push(JSON.stringify({ name: scenario.name, error: captured.error }));
    continue;
  }
  const { spawn, frame, raw } = captured;
  const env = Object.fromEntries(Object.entries(spawn.env).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
  const request = { ...frame.request };
  lines.push(
    JSON.stringify({
      name: scenario.name,
      command: spawn.command,
      args: spawn.args,
      cwd: spawn.cwd ?? null,
      env,
      frameType: frame.type,
      request,
      requestJson: JSON.stringify(request),
      rawPrefix: raw.slice(0, raw.indexOf('"request"')),
    }),
  );
}
writeFileSync(outPath, lines.join("\n") + "\n");
console.log(`recorded ${lines.length} scenarios`);
process.exit(0);
