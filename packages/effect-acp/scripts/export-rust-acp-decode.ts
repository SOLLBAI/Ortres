// Exports the ACP wire decoders Ortres reads (scripts/rust-acp-decode-roots.ts) as a decode
// table for the Rust port: rust/schema/acp-decode.json. The table is read from the Effect Schema
// ASTs of the generated schemas, so it follows `pnpm generate`. `--check` fails on drift.
//
// Node kinds: string, number, boolean, null, never, unknown, json, literal {v}, union {of},
// array {items}, object {props: [name, optional, node][], index: node[]}, ref {name}. Any node
// may carry `checks`: int, gte {v}, lte {v}, finite, minLength {v}, notOneOf {v: string[]},
// upper3 (`^[A-Z]{3}$`).
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as SchemaAST from "effect/SchemaAST";

import { roots } from "./rust-acp-decode-roots.ts";

type TableNode = { readonly t: string; readonly [key: string]: unknown };

const OUTPUT = NodePath.join(import.meta.dirname, "../../../rust/schema/acp-decode.json");

const names = new Map<SchemaAST.AST, string>();
const used = new Set<string>();
const defs: Record<string, TableNode> = {};
const pending: Array<readonly [SchemaAST.AST, string]> = [];

function refName(ast: SchemaAST.AST): string {
  const existing = names.get(ast);
  if (existing !== undefined) return existing;
  const identifier = ast.annotations?.identifier;
  const base = typeof identifier === "string" ? identifier : "Anonymous";
  let name = base;
  for (let n = 2; used.has(name); n++) name = `${base}#${n}`;
  used.add(name);
  names.set(ast, name);
  pending.push([ast, name]);
  return name;
}

// `^(?!(?:\x61gent|\x74erminal)$)[\s\S]*$`: any string but these.
const NOT_ONE_OF = /^\^\(\?!\(\?:(.*)\)\$\)\[\\s\\S\]\*\$$/;

function exportCheck(check: SchemaAST.Check<unknown>): ReadonlyArray<TableNode> {
  if (check._tag === "FilterGroup") return check.checks.flatMap(exportCheck);
  const representation = check.annotations?.representation as
    | { readonly id: string; readonly payload: unknown }
    | undefined;
  const payload = representation?.payload as Record<string, unknown> | null | undefined;
  switch (representation?.id) {
    case "effect/schema/isInt":
      return [{ t: "int" }];
    case "effect/schema/isFinite":
      return [{ t: "finite" }];
    case "effect/schema/isGreaterThanOrEqualTo":
      return [{ t: "gte", v: payload?.minimum }];
    case "effect/schema/isLessThanOrEqualTo":
      return [{ t: "lte", v: payload?.maximum }];
    case "effect/schema/isMinLength":
      return [{ t: "minLength", v: payload?.minLength }];
    case "effect/schema/isPattern": {
      if (typeof payload?.source !== "string" || payload.flags !== "") break;
      const regExp = new RegExp(payload.source);
      if (regExp.source === "^[A-Z]{3}$") return [{ t: "upper3" }];
      const match = NOT_ONE_OF.exec(regExp.source);
      if (match?.[1] === undefined) break;
      const values = match[1]
        .split("|")
        .map((value) =>
          value.replace(/\\x([0-9a-f]{2})/gi, (_, hex: string) =>
            String.fromCharCode(parseInt(hex, 16)),
          ),
        );
      // The table form must mean exactly what the pattern means.
      for (const probe of [...values, "", "x", `${values[0]}x`, `_${values[0]}`]) {
        if (regExp.test(probe) === values.includes(probe)) {
          throw new Error(`notOneOf does not match ${regExp.source} on ${JSON.stringify(probe)}`);
        }
      }
      return [{ t: "notOneOf", v: values }];
    }
  }
  throw new Error(`Unsupported check: ${JSON.stringify(representation ?? check.annotations)}`);
}

// Named schemas become shared definitions; `inline` exports a definition's own body.
function exportNode(ast: SchemaAST.AST, inline = false): TableNode {
  if (!inline && typeof ast.annotations?.identifier === "string") {
    return { t: "ref", name: refName(ast) };
  }
  if (ast.encoding !== undefined) throw new Error(`Unsupported transformation on ${ast._tag}`);
  const checks = ast.checks?.flatMap(exportCheck);
  const node = exportShape(ast);
  return checks === undefined || checks.length === 0 ? node : { ...node, checks };
}

function exportShape(ast: SchemaAST.AST): TableNode {
  switch (ast._tag) {
    case "String":
      return { t: "string" };
    case "Number":
      return { t: "number" };
    case "Boolean":
      return { t: "boolean" };
    case "Null":
      return { t: "null" };
    case "Never":
      return { t: "never" };
    case "Unknown":
      return { t: "unknown" };
    case "Literal":
      if (typeof ast.literal === "bigint") break;
      return { t: "literal", v: ast.literal };
    case "Union":
      return { t: "union", of: ast.types.map((type) => exportNode(type)) };
    case "Arrays":
      if (ast.elements.length !== 0 || ast.rest.length !== 1) break;
      return { t: "array", items: exportNode(ast.rest[0]!) };
    case "Objects":
      return {
        t: "object",
        props: ast.propertySignatures.map((property) => {
          if (typeof property.name !== "string") throw new Error("Symbol property");
          return [
            property.name,
            property.type.context?.isOptional === true,
            exportNode(property.type),
          ];
        }),
        index: ast.indexSignatures.map((index) => {
          if (index.parameter._tag !== "String" || index.parameter.checks !== undefined) {
            throw new Error(`Unsupported index key ${index.parameter._tag}`);
          }
          return exportNode(index.type);
        }),
      };
    case "Suspend":
      return exportNode(ast.thunk());
    case "Declaration": {
      const representation = ast.annotations?.representation as
        | { readonly id?: string }
        | undefined;
      if (representation?.id === "effect/schema/Json" && ast.typeParameters.length === 0) {
        return { t: "json" };
      }
      break;
    }
  }
  throw new Error(`Unsupported schema node ${ast._tag}`);
}

const table: { roots: Record<string, TableNode>; defs: Record<string, TableNode> } = {
  roots: {},
  defs,
};
for (const [name, schema] of roots) table.roots[name] = exportNode(schema.ast);
for (let next = pending.shift(); next !== undefined; next = pending.shift()) {
  defs[next[1]] = exportNode(next[0], true);
}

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
