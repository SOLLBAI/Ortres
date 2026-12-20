// Runs Node's real Grok, Pi, Omp and Muse usage formats on the synthetic lines of scenario.json
// (`parseLine`, one scan state per provider for Pi and Omp), and the Grok, Pi and Omp readers'
// `directories` for the environments it lists, with HOME pointing at a fresh temp directory
// (fake ids only; no real transcript or home is read).
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/ node record.mts scenario.json > node.ndjson
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as NodeServices from "@effect/platform-node/NodeServices";

const src = process.env.ORTRES_SRC;
const HostProcess = await import("@ortres/shared/HostProcess");
const grok = await import(src + "packages/provider-grok/src/server/usage.ts");
const pi = await import(src + "packages/provider-pi/src/server/usage.ts");
const muse = await import(src + "packages/provider-muse/src/server/usage.ts");
const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const out = (value: unknown) => console.log(JSON.stringify(value));
const root = mkdtempSync(join(tmpdir(), "ortres-usage-drivers-rec-"));
const home = join(root, "home");
const fill = (value: string) => value.replace("<root>", root);
const unfill = (value: string) =>
  value.startsWith(root) ? "<root>" + value.slice(root.length).split("\\").join("/") : value;

const omp = pi.makePiUsageReader({ provider: "omp", defaultAgentDirSegments: [".omp", "agent"] });
const readers = { pi: pi.piUsageReader, omp };
for (const [provider, format] of [["grok", grok.grokUsageFormat], ["muse", muse.museUsageFormat]] as const) {
  for (const line of scenario[provider]) out({ step: "line", provider, line, records: format.parseLine(line, undefined) });
}
for (const [provider, reader] of Object.entries(readers)) {
  const state = reader.format.state!.initial();
  for (const line of scenario.pi) {
    out({ step: "line", provider, line, records: reader.format.parseLine(line, state), state: { ...state } });
  }
}

const run = <A,>(effect: Effect.Effect<A, never, any>) =>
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
const environment = (env: Record<string, string>) =>
  Object.fromEntries(Object.entries(env).map(([name, value]) => [name, fill(value)]));
for (const env of scenario.directories.grok) {
  const dirs = await run(
    grok.grokUsageReader.directories(
      { instanceId: "grok", config: undefined, environment: environment(env), configured: false },
      { awaitRefresh: false },
    ),
  );
  out({ step: "directories", provider: "grok", env, dirs: dirs.map((dir: any) => ({ ...dir, dir: unfill(dir.dir) })) });
}
for (const [provider, reader] of Object.entries(readers)) {
  for (const { env, config } of scenario.directories.pi) {
    const dirs = await run(
      reader.directories(
        { instanceId: provider, config, environment: environment(env), configured: config !== undefined },
        { awaitRefresh: false },
      ),
    );
    out({ step: "directories", provider, env, config, dirs: dirs.map((dir: any) => ({ ...dir, dir: unfill(dir.dir) })) });
  }
}
out({ step: "home", home: unfill(home) });
rmSync(root, { recursive: true, force: true });
