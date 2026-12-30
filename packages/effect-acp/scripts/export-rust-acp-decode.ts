// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
// Exports the ACP wire decoders Ortres reads (scripts/rust-acp-decode-roots.ts) as a decode table
// for the Rust port: rust/schema/acp-decode.json. The table is read from the Effect Schema ASTs of
// the generated schemas, so it follows `pnpm generate`. `--check` fails on drift.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createExporter, type TableNode } from "../../contracts/scripts/rust-decode-table.ts";
import { roots } from "./rust-acp-decode-roots.ts";

const OUTPUT = NodePath.join(import.meta.dirname, "../../../rust/schema/acp-decode.json");

const exporter = createExporter();
const { defs } = exporter;
const table: { roots: Record<string, TableNode>; defs: Record<string, TableNode> } = {
  roots: {},
  defs,
};
for (const [name, schema] of roots) table.roots[name] = exporter.node(schema.ast);
exporter.drain();

const json = `${JSON.stringify(table, null, 1)}\n`;
if (process.argv.includes("--check")) {
  const current = NodeFS.existsSync(OUTPUT) ? NodeFS.readFileSync(OUTPUT, "utf8") : "";
  if (current !== json) {
    console.error(`${OUTPUT} is out of date; run: node scripts/export-rust-acp-decode.ts`);
    process.exit(1);
  }
} else {
  NodeFS.writeFileSync(OUTPUT, json);
  console.log(
    `Wrote ${OUTPUT}: ${Object.keys(table.roots).length} roots, ${Object.keys(defs).length} definitions`,
  );
}
