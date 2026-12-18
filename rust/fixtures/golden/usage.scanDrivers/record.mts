// Runs Node's real OpenCode and Kilo Code scan readers (`openCodeUsageReader.scan`,
// `kiloUsageReader.scan`) and `readAntigravityUsage` on the synthetic databases and files of
// scenario.json, written to a fresh temp directory (fake ids only; no real data is read).
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/ node record.mts scenario.json > node.ndjson
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync, utimesSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as NodeServices from "@effect/platform-node/NodeServices";

const src = process.env.ORTRES_SRC;
const HostProcess = await import("@ortres/shared/HostProcess");
const opencode = await import(src + "packages/provider-opencode/src/server/usage.ts");
const kilo = await import(src + "packages/provider-acp-registry/src/server/kiloUsage.ts");
const antigravity = await import(src + "apps/server/src/provider/Drivers/antigravityUsageReader.ts");
const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = (value: unknown) => console.log(JSON.stringify(value));
const root = mkdtempSync(join(tmpdir(), "ortres-usage-scan-rec-"));
const at = (path: string) => join(root, ...path.split("/"));
const home = at("home");
mkdirSync(home, { recursive: true });
for (const [path, statements] of Object.entries(scenario.databases)) {
  mkdirSync(dirname(at(path)), { recursive: true });
  const db = new DatabaseSync(at(path));
  for (const statement of statements as string[]) db.exec(statement);
  db.close();
}
for (const [path, file] of Object.entries(scenario.files) as [string, any][]) {
  mkdirSync(dirname(at(path)), { recursive: true });
  if (file.content !== undefined) writeFileSync(at(path), file.content);
  utimesSync(at(path), file.mtime / 1000, file.mtime / 1000);
}
const fill = (value: string) => value.replaceAll("<root>", root);
const unfill = (value: string) =>
  value.startsWith(root) ? "<root>" + value.slice(root.length).split("\\").join("/") : value;
const environment = (env: Record<string, string>) =>
  Object.fromEntries(Object.entries(env).map(([name, value]) => [name, fill(value)]));
const run = <A,>(effect: Effect.Effect<A, any, any>) =>
  Effect.runPromise(
    effect.pipe(
      Effect.provide(
        Layer.mergeAll(
          NodeServices.layer,
          Layer.succeed(HostProcess.HomeDirectory, home),
          Layer.succeed(HostProcess.Platform, process.platform),
        ),
      ),
    ) as Effect.Effect<A>,
  );
const files = (list: any) =>
  list === null
    ? null
    : list.map((file: any) => ({ ...file, path: unfill(file.path), ...(file.root ? { root: unfill(file.root) } : {}) }));
const since = scenario.sinceMs;
for (const [provider, reader] of [
  ["opencode", opencode.openCodeUsageReader],
  ["kilo", kilo.kiloUsageReader],
] as const) {
  const instances = scenario[provider].map((env: Record<string, string>, index: number) => ({
    instanceId: `${provider}-${index}`,
    config: undefined,
    environment: environment(env),
    configured: true,
  }));
  for (const group of [...instances.map((instance: any) => [instance]), instances]) {
    const sources = await run(
      reader.scan({
        instances: group,
        settings: {} as any,
        windowStartMs: since,
        retentionCutoffMs: since,
        awaitRefresh: false,
      }),
    );
    out({
      step: "scan",
      provider,
      envs: group.map((instance: any) => scenario[provider][Number(instance.instanceId.split("-").pop())]),
      sources: sources.map((source: any) => ({ ...source, dir: unfill(source.dir), files: files(source.files) })),
    });
  }
}
const dirs = scenario.antigravity.map((dir: string) => at(dir));
const conversations = dirs.map((dir: string, index: number) =>
  index === 0 ? join(dir, "conversations") : dir,
);
const read = await run(antigravity.readAntigravityUsage(conversations, since));
out({
  step: "antigravity",
  dirs: conversations.map(unfill),
  files: files(read.files),
  errors: read.errors.map(unfill),
});
out({ step: "home", home: unfill(home) });
rmSync(root, { recursive: true, force: true });
