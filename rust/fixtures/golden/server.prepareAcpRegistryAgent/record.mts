// Runs `prepare` of Node's AcpRegistryCatalog on cases.json, in order over one empty base
// directory, and records what it answers and leaves on disk. `npm-receipt.json` is the receipt
// of a package that the fake npm.cmd installs, so this runs on Windows.
// Usage, with this file copied into a checkout's packages/provider-acp-registry:
//   node record.mts <this folder>
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Cause from "effect/Cause";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as HttpClient from "effect/http/HttpClient";
import * as HttpClientResponse from "effect/http/HttpClientResponse";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Contracts from "@ortres/contracts";
import * as TestProviderHost from "@ortres/provider-testing/TestProviderHost";
import * as Support from "./src/server/AcpRegistrySupport.ts";

const folder = process.argv[2]!;
const read = (name: string) => NodeFS.readFileSync(NodePath.join(folder, name), "utf8");
const write = (name: string, text: string) =>
  NodeFS.writeFileSync(NodePath.join(folder, name), text);
const temporary = () => NodeFS.realpathSync.native(NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "acp-prepare-")));

const catalogIn = (base: string, registry: string, environment: Record<string, string>) =>
  Support.makeAcpRegistryCatalog({
    cacheDir: NodePath.join(base, "caches"),
    toolsDir: NodePath.join(base, "tools"),
    registryUrl: "https://registry.test/registry.json",
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        NodeServices.layer,
        NodeCrypto.layer,
        TestProviderHost.layer().pipe(
          Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
        ),
        Layer.succeed(HostProcess.Platform, "win32"),
        Layer.succeed(HostProcess.Architecture, "x64"),
        Layer.succeed(HostProcess.Environment, environment),
        Layer.succeed(
          HttpClient.HttpClient,
          HttpClient.make((request: { url: string }) => {
            const body = request.url.endsWith("registry.json")
              ? registry
              : request.url.endsWith("agent.exe")
                ? "agent"
                : undefined;
            return Effect.succeed(
              HttpClientResponse.fromWeb(
                request,
                new Response(body ?? "", { status: body === undefined ? 404 : 200 }),
              ),
            );
          }),
        ),
      ),
    ),
  );

const encodeError = Schema.encodeSync(Contracts.AcpRegistryOperationError);

function tree(root: string, at = root): Record<string, string> {
  const entries = NodeFS.readdirSync(at, { withFileTypes: true });
  const name = (path: string) => NodePath.relative(root, path).replaceAll("\\", "/");
  if (entries.length === 0) return { [`${name(at)}/`]: "" };
  return Object.assign(
    {},
    ...entries.map((entry) => {
      const path = NodePath.join(at, entry.name);
      return entry.isDirectory()
        ? tree(root, path)
        : { [name(path)]: NodeFS.readFileSync(path, "utf8") };
    }),
  );
}

const base = temporary();
const catalog = await Effect.runPromise(catalogIn(base, read("registry.json"), { PATH: "" }));
const lines = [];
for (const { name, payload } of JSON.parse(read("cases.json"))) {
  const exit = await Effect.runPromiseExit(
    catalog.prepare(payload).pipe(Effect.mapError(Support.toAcpRegistryOperationError)),
  );
  const outcome = Exit.isSuccess(exit)
    ? { ok: exit.value }
    : { err: encodeError(Cause.squash(exit.cause)) };
  lines.push(JSON.stringify({ name, payload, exit: outcome }));
}
write("node.ndjson", `${lines.join("\n")}\n`);
write("tree-after.json", `${JSON.stringify(tree(NodePath.join(base, "tools")), null, 2)}\n`);
NodeFS.rmSync(base, { recursive: true, force: true });

const npmBase = temporary();
const bin = NodePath.join(npmBase, "fake-node");
NodeFS.mkdirSync(bin);
NodeFS.copyFileSync(NodePath.join(folder, "npm.cmd"), NodePath.join(bin, "npm.cmd"));
const manifest = NodePath.join(npmBase, "manifest.json");
NodeFS.writeFileSync(
  manifest,
  JSON.stringify({ name: "@example/acp", version: "1.2.3", bin: { "example-agent": "cli.js" } }),
);
const system = process.env.SystemRoot!;
const npm = await Effect.runPromise(
  catalogIn(
    npmBase,
    JSON.stringify({
      version: "1.0.0",
      agents: [
        {
          id: "example-agent",
          name: "Example Agent",
          version: "1.2.3",
          description: "ACP Registry test agent",
          distribution: { npx: { package: "@example/acp@1.2.3" } },
        },
      ],
    }),
    {
      SystemRoot: system,
      ComSpec: NodePath.join(system, "System32", "cmd.exe"),
      PATHEXT: ".COM;.EXE;.BAT;.CMD",
      PATH: `${bin};${NodePath.join(system, "System32")}`,
      FAKE_LOG: NodePath.join(npmBase, "log"),
      FAKE_MANIFEST: manifest,
    },
  ),
);
await Effect.runPromise(npm.prepare({ agentId: "example-agent" }));
const receipts = NodePath.join(npmBase, "caches", "acp-registry", "package-installs");
const [receipt] = NodeFS.readdirSync(receipts);
write(
  "npm-receipt.json",
  NodeFS.readFileSync(NodePath.join(receipts, receipt!), "utf8").replaceAll(
    JSON.stringify(npmBase).slice(1, -1),
    "<root>",
  ),
);
NodeFS.rmSync(npmBase, { recursive: true, force: true });
process.exit(0);
