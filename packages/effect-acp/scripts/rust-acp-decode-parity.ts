// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
// Parity cases for the Rust ACP decoders (ortres-provider `acp_decode`): every fixture plus
// generated messages for each decoder in rust/schema/acp-decode.json (valid ones, then dropped
// keys, extra keys, wrong types, union edge cases, out-of-order integer keys), each decoded by
// the real Effect Schema decoders.
//
//   node scripts/rust-acp-decode-parity.ts <out.json> [samplesPerRoot=10] [seed=1]
//
// Each case is {root, input (JSON text), ok, output}. The Rust test reads such a file.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as Schema from "effect/Schema";

import { roots } from "./rust-acp-decode-roots.ts";

type Json =
  | null
  | boolean
  | number
  | string
  | ReadonlyArray<Json>
  | { readonly [key: string]: Json };
type TableNode = { readonly t: string; readonly [key: string]: unknown };

const [out = "acp-decode-cases.json", perRootArg = "10", seedArg = "1"] = process.argv.slice(2);
const table = JSON.parse(
  NodeFS.readFileSync(
    NodePath.join(import.meta.dirname, "../../../rust/schema/acp-decode.json"),
    "utf8",
  ),
) as { roots: Record<string, TableNode>; defs: Record<string, TableNode> };

let seed = Number(seedArg) >>> 0 || 1;
const rand = () => {
  seed ^= seed << 13;
  seed >>>= 0;
  seed ^= seed >>> 17;
  seed ^= seed << 5;
  seed >>>= 0;
  return seed / 4294967296;
};
const int = (n: number) => Math.floor(rand() * n);
const pick = <A>(values: ReadonlyArray<A>): A => values[int(values.length)]!;
const chance = (p: number) => rand() < p;

const STRINGS = ["", "x", "text", "_custom", "ABC", "abc", "é😀", "0", "idle", "form", "url"];
const NUMBERS = [0, 1, 2, 7, -1, 1.5, 65535, 65536, 2 ** 53 - 1, 2 ** 53, 1e21, -0.5];
const randomJson = (depth: number): Json => {
  const kind = depth > 2 ? int(4) : int(6);
  if (kind === 0) return null;
  if (kind === 1) return chance(0.5);
  if (kind === 2) return pick(NUMBERS);
  if (kind === 3) return pick(STRINGS);
  if (kind === 4) return Array.from({ length: int(3) }, () => randomJson(depth + 1));
  return Object.fromEntries(
    Array.from({ length: int(3) }, () => [pick(STRINGS), randomJson(depth + 1)]),
  );
};

const deref = (node: TableNode): TableNode =>
  node.t === "ref" ? deref(table.defs[node.name as string]!) : node;

/** A value meant to fit `node` (checks and deep unions may still reject it). */
function sample(node: TableNode, depth: number): Json {
  const checks = (node.checks ?? []) as ReadonlyArray<TableNode>;
  switch (node.t) {
    case "ref":
      return sample(table.defs[node.name as string]!, depth);
    case "string": {
      const notOneOf = checks.find((check) => check.t === "notOneOf")?.v as
        | ReadonlyArray<string>
        | undefined;
      if (notOneOf !== undefined && chance(0.3)) return pick(notOneOf);
      if (checks.some((check) => check.t === "upper3")) return pick(["USD", "EUR", "usd", "US"]);
      return pick(STRINGS);
    }
    case "number":
      return checks.some((check) => check.t === "int") && chance(0.8)
        ? pick([0, 1, 2, 3, 42])
        : pick(NUMBERS);
    case "boolean":
      return chance(0.5);
    case "null":
      return null;
    case "never":
      return null;
    case "unknown":
    case "json":
      return randomJson(depth);
    case "literal":
      return node.v as Json;
    case "union": {
      const members = node.of as ReadonlyArray<TableNode>;
      // Deep down, prefer leaves so samples stay small.
      if (depth > 5) {
        const leaf = members.find((member) =>
          ["null", "literal", "string", "number", "boolean"].includes(deref(member).t),
        );
        if (leaf !== undefined) return sample(leaf, depth + 1);
      }
      return sample(pick(members), depth + 1);
    }
    case "array":
      return Array.from({ length: depth > 5 ? 0 : int(3) }, () =>
        sample(node.items as TableNode, depth + 1),
      );
    case "object": {
      const result: Record<string, Json> = {};
      for (const [name, optional, type] of node.props as ReadonlyArray<
        [string, boolean, TableNode]
      >) {
        if (optional && (depth > 4 ? chance(0.85) : chance(0.4))) continue;
        result[name] = sample(type, depth + 1);
      }
      for (const index of node.index as ReadonlyArray<TableNode>) {
        for (let i = int(3); i > 0; i--)
          result[pick(["k", "extra", "7", "_meta2"])] = sample(index, depth + 1);
      }
      return result;
    }
  }
  throw new Error(`Unknown node ${node.t}`);
}

/** Random structural edits: drop or add keys, swap types, change strings. */
function mutate(value: Json, depth = 0): Json {
  if (Array.isArray(value)) {
    if (value.length > 0 && chance(0.5)) {
      const index = int(value.length);
      return value.map((entry, i) => (i === index ? mutate(entry, depth + 1) : entry));
    }
    return chance(0.5) ? [...value, randomJson(2)] : pick([{}, "x", null]);
  }
  if (value !== null && typeof value === "object") {
    const keys = Object.keys(value);
    const choice = int(5);
    if (choice === 0 && keys.length > 0) {
      const drop = pick(keys);
      return Object.fromEntries(Object.entries(value).filter(([key]) => key !== drop));
    }
    if (choice === 1)
      return {
        ...value,
        [pick(["extra", "3", "0", "_meta", "type", "sessionUpdate"])]: randomJson(2),
      };
    if (choice <= 3 && keys.length > 0) {
      const key = pick(keys);
      return { ...value, [key]: mutate((value as Record<string, Json>)[key]!, depth + 1) };
    }
    return pick([[], "x", 1, null]);
  }
  if (typeof value === "string") return pick([...STRINGS, 1, null, value.toUpperCase()]);
  if (typeof value === "number") return pick([...NUMBERS, "1", null]);
  if (typeof value === "boolean") return pick([!value, "true", 0]);
  return pick(["x", 0, false, {}, []]);
}

/** JSON text that keeps integer-like keys where they were added, unlike JSON.stringify. */
function text(value: Json, scramble: boolean): string {
  if (Array.isArray(value)) return `[${value.map((entry) => text(entry, scramble)).join(",")}]`;
  if (value !== null && typeof value === "object") {
    let entries = Object.entries(value);
    if (scramble && entries.length > 1 && chance(0.5)) entries = [...entries.slice(1), entries[0]!];
    return `{${entries.map(([key, entry]) => `${JSON.stringify(key)}:${text(entry, scramble)}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

const decoders = new Map(
  roots.map(([name, schema]) => [name, Schema.decodeUnknownExit(schema as Schema.Codec<unknown>)]),
);
const cases: Array<{ root: string; input: string; ok: boolean; output: unknown }> = [];
const add = (root: string, input: string) => {
  const exit = decoders.get(root)!(JSON.parse(input));
  cases.push(
    exit._tag === "Success"
      ? { root, input, ok: true, output: exit.value }
      : { root, input, ok: false, output: null },
  );
};

const fixtures = NodePath.join(import.meta.dirname, "../test/fixtures");
add(
  "response:initialize",
  NodeFS.readFileSync(NodePath.join(fixtures, "antigravity-initialize.json"), "utf8"),
);

const perRoot = Number(perRootArg);
for (const root of Object.keys(table.roots)) {
  for (let i = 0; i < perRoot; i++) {
    const valid = sample(table.roots[root]!, 0);
    add(root, text(valid, chance(0.3)));
    let mutated = valid;
    for (let n = 1 + int(3); n > 0; n--) mutated = mutate(mutated);
    add(root, text(mutated, chance(0.3)));
  }
}

NodeFS.writeFileSync(out, `[\n${cases.map((entry) => JSON.stringify(entry)).join(",\n")}\n]\n`);
const ok = cases.filter((entry) => entry.ok).length;
console.log(JSON.stringify({ cases: cases.length, decoded: ok, rejected: cases.length - ok }));
