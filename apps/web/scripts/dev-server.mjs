// Starts `vp dev` with a V8 heap cap on the Vite dev server. Vite runs in a child Node process
// of `vp`, so the cap goes through NODE_OPTIONS. The caller's NODE_OPTIONS comes after it, so
// `NODE_OPTIONS=--max-old-space-size=<MB>` overrides the cap and profiling flags still apply.
import * as NodeChildProcess from "node:child_process";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";

const HEAP_LIMIT_MB = 3072;

const require = NodeModule.createRequire(import.meta.url);
const vp = NodePath.join(NodePath.dirname(require.resolve("vite-plus/package.json")), "bin/vp");
const nodeOptions = [`--max-old-space-size=${HEAP_LIMIT_MB}`, process.env.NODE_OPTIONS ?? ""]
  .join(" ")
  .trim();

const child = NodeChildProcess.spawn(process.execPath, [vp, "dev", ...process.argv.slice(2)], {
  stdio: "inherit",
  env: { ...process.env, NODE_OPTIONS: nodeOptions },
});
for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => child.kill(signal));
}
child.on("exit", (code) => process.exit(code ?? 1));
