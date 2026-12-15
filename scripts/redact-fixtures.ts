// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - a one-shot CLI with no Effect runtime.
// Redacts proxy recordings for rust/fixtures/ws, joining the U+001E frame parts the server
// sends when the client connects with ?frameParts=1.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { joinFrameParts, redactFixtureLines } from "./lib/redact-fixture.ts";

const USAGE =
  "node scripts/redact-fixtures.ts --in <dir with proxy .ndjson files> --out rust/fixtures/ws --home <your home dir> [--host <machine name, default this one>] [--redact <word>]...";

function readLines(file: string): string[] {
  return NodeFS.readFileSync(file, "utf8")
    .split(/\r?\n/)
    .filter((line) => line.length > 0);
}

function main(): void {
  const { values } = NodeUtil.parseArgs({
    options: {
      in: { type: "string" },
      out: { type: "string" },
      home: { type: "string" },
      host: { type: "string", default: NodeOS.hostname() },
      redact: { type: "string", multiple: true, default: [] },
    },
    strict: true,
  });
  if (values.in === undefined || values.out === undefined || values.home === undefined) {
    throw new Error(`--in, --out and --home are required.\n${USAGE}`);
  }
  const inputDir = NodePath.resolve(values.in);
  const outputDir = NodePath.resolve(values.out);
  NodeFS.mkdirSync(outputDir, { recursive: true });

  const files = NodeFS.readdirSync(inputDir)
    .filter((name) => name.endsWith(".ndjson"))
    .sort((left, right) => left.localeCompare(right, undefined, { numeric: true }));
  for (const name of files) {
    const lines = readLines(NodePath.join(inputDir, name));
    const redacted = redactFixtureLines(joinFrameParts(lines), values.home, {
      host: values.host,
      words: values.redact,
    });
    NodeFS.writeFileSync(NodePath.join(outputDir, name), `${redacted.join("\n")}\n`);
    console.log(`${name}: ${lines.length} lines in, ${redacted.length} lines out`);
  }
}

main();
