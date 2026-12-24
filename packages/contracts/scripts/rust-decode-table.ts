// Turns Effect Schema ASTs into the decode table that `acp_decode.rs` interprets. Its `Kind` and
// `Check` list what a node can be. Shared by the ACP exporter in packages/effect-acp and
// export-rust-thread-decode.ts.
import * as SchemaAST from "effect/SchemaAST";

export type TableNode = { readonly t: string; readonly [key: string]: unknown };

/** What a caller reads differently; every member is asked before the shared reading. */
export interface Extensions {
  /** A node with a transformation. Without this member, transformations are refused. */
  readonly encoded?: (ast: SchemaAST.AST, exporter: Exporter) => TableNode;
  readonly check?: (check: SchemaAST.Check<unknown>) => ReadonlyArray<TableNode> | undefined;
  readonly shape?: (ast: SchemaAST.AST, exporter: Exporter) => TableNode | undefined;
}

export interface Exporter {
  readonly defs: Record<string, TableNode>;
  readonly ref: (ast: SchemaAST.AST) => TableNode;
  readonly node: (ast: SchemaAST.AST, inline?: boolean) => TableNode;
  /** The node without its transformation: its shape and checks. */
  readonly shape: (ast: SchemaAST.AST) => TableNode;
  readonly checks: (ast: SchemaAST.AST) => ReadonlyArray<TableNode>;
  /** Exports the definitions the nodes so far refer to. */
  readonly drain: () => void;
}

// `^(?!(?:\x61gent|\x74erminal)$)[\s\S]*$`: any string but these.
const NOT_ONE_OF = /^\^\(\?!\(\?:(.*)\)\$\)\[\\s\\S\]\*\$$/;

export function createExporter(extensions: Extensions = {}): Exporter {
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

  function exportCheck(check: SchemaAST.Check<unknown>): ReadonlyArray<TableNode> {
    const extended = extensions.check?.(check);
    if (extended !== undefined) return extended;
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

  const checksOf = (ast: SchemaAST.AST) => ast.checks?.flatMap(exportCheck) ?? [];

  function withChecks(ast: SchemaAST.AST): TableNode {
    const checks = checksOf(ast);
    const node = exportShape(ast);
    return checks.length === 0 ? node : { ...node, checks };
  }

  // Named schemas become shared definitions; `inline` exports a definition's own body.
  function exportNode(ast: SchemaAST.AST, inline = false): TableNode {
    if (!inline && typeof ast.annotations?.identifier === "string") {
      return { t: "ref", name: refName(ast) };
    }
    if (ast.encoding !== undefined) {
      if (extensions.encoded !== undefined) return extensions.encoded(ast, exporter);
      throw new Error(`Unsupported transformation on ${ast._tag}`);
    }
    return withChecks(ast);
  }

  function exportShape(ast: SchemaAST.AST): TableNode {
    const extended = extensions.shape?.(ast, exporter);
    if (extended !== undefined) return extended;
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

  const exporter: Exporter = {
    defs,
    ref: (ast) => ({ t: "ref", name: refName(ast) }),
    node: exportNode,
    shape: withChecks,
    checks: checksOf,
    drain: () => {
      for (let next = pending.shift(); next !== undefined; next = pending.shift()) {
        defs[next[1]] = exportNode(next[0], true);
      }
    },
  };
  return exporter;
}
