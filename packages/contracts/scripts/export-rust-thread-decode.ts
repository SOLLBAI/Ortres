// Writes rust/schema/thread-decode.json: how the peer relay decodes thread payloads from a linked
// environment. Each decoder gives `encode(decode(input))`, what the relay's own client receives.
// Transformations and custom checks are recognised by name and implemented in `acp_decode.rs`; an
// unknown one fails the export. `--check` fails on drift.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as Schema from "effect/Schema";
import * as SchemaAST from "effect/SchemaAST";
import * as SchemaGetter from "effect/SchemaGetter";

import { AssistantCitation } from "../src/assistantCitations.ts";
import { GitRefName, TrimmedNonEmptyString } from "../src/baseSchemas.ts";
import { SnapShotAccessibility } from "../src/chatAttachment.ts";
import * as ComposerContext from "../src/composerContext.ts";
import * as Orchestration from "../src/orchestrationV2.ts";
import { createExporter, type Exporter, type TableNode } from "./rust-decode-table.ts";

const OUTPUT = NodePath.join(import.meta.dirname, "../../../rust/schema/thread-decode.json");

/** The relay's decoders, with the key of the records an `ids` table covers in each. */
export const roots = [
  ["stream_item", Orchestration.OrchestrationV2ThreadStreamItem],
  ["history_page", Orchestration.OrchestrationV2ThreadHistoryPage],
  ["turn_item", Orchestration.OrchestrationV2GetTurnItemResult],
] as const;

export const PATTERNS = [
  "^[a-zA-Z][a-zA-Z0-9_-]*$",
  "^[a-z][a-z0-9-]*$",
  "^(?!(?:con|prn|aux|nul|com\\d|lpt\\d)$)[a-z0-9](?:[a-z0-9-]{0,47})$",
  "^[a-z0-9_-]+$",
  "^image\\/",
  "^data:image\\/png;base64,",
  "^(?!(?:image|file)$)",
  "^[a-z][a-z0-9-]{0,39}$",
  "^(?!(?:image|file|terminal|element|preview-annotation|review-comment|mention|skill|thread|environment|response)$)",
  "^[A-Za-z0-9._-]+$",
];

const encodedSide = (ast: SchemaAST.AST): SchemaAST.AST => {
  const last = ast.encoding?.at(-1);
  return last === undefined ? ast : encodedSide(last.to);
};

const filterOf = (schema: { readonly ast: SchemaAST.AST }, index = 0) => {
  const check = schema.ast.checks?.[index];
  if (check === undefined) throw new Error("A custom check moved");
  return check;
};

const records = ComposerContext.OrchestrationMessageContext.fields.records;
const custom = new Map<SchemaAST.Check<unknown>, TableNode | null>([
  [filterOf(TrimmedNonEmptyString), { t: "nonBlank" }],
  [filterOf(GitRefName), { t: "nonBlankAscii" }],
  [filterOf(SnapShotAccessibility), { t: "custom", name: "accessibility" }],
  [filterOf(ComposerContext.TerminalContextRecord), { t: "custom", name: "lineRange" }],
  [filterOf(ComposerContext.ReviewCommentContextRecord), { t: "custom", name: "indexRange" }],
  [
    filterOf(ComposerContext.UnknownContextRecord.fields.payload),
    { t: "custom", name: "jsonPayload" },
  ],
  [filterOf(AssistantCitation), { t: "custom", name: "citation" }],
  // Skipping the elements that do not decode leaves no holes.
  [filterOf(records, 0), null],
  [filterOf(records, 1), { t: "custom", name: "uniqueContextIds" }],
  [
    filterOf({ ast: encodedSide(Schema.toCodecJson(records).ast) }, 1),
    { t: "custom", name: "recordsSize" },
  ],
]);

function exportCheck(check: SchemaAST.Check<unknown>): ReadonlyArray<TableNode> | undefined {
  const known = custom.get(check);
  if (known !== undefined) return known === null ? [] : [known];
  const representation = check.annotations?.representation as
    | { readonly id: string; readonly payload: unknown }
    | undefined;
  const payload = representation?.payload as Record<string, unknown> | null | undefined;
  switch (representation?.id) {
    case "effect/schema/isMaxLength":
      return [{ t: "maxLength", v: payload?.maxLength }];
    case "effect/schema/isPattern": {
      const source = new RegExp(String(payload?.source)).source;
      if (!PATTERNS.includes(source)) throw new Error(`Unsupported pattern: ${source}`);
      return [{ t: "pattern", v: source, flags: payload?.flags }];
    }
  }
  return undefined;
}

const sourceOf = (link: SchemaAST.Link): string => {
  const decode = (link.transformation as any).decode;
  return String(decode?.run ?? decode?.transform ?? decode);
};
const isPassthrough = (link: SchemaAST.Link) =>
  (link.transformation as any).decode === SchemaGetter.passthrough();
const hasSource = (ast: SchemaAST.AST, text: string) =>
  ast.encoding?.some((link) => sourceOf(link).includes(text)) === true;

const UNKNOWN_MEMBER = "new UnknownUnionMember";
const UNKNOWN_ELEMENT = "Option.some(t)";
const LEGACY_SUBAGENT = "childThreadId === undefined";
const KIND_FALLBACKS = ['({ kind: "background_task" })', "parentTaskId"];

const literalsOf = (ast: SchemaAST.AST): ReadonlyArray<string> =>
  ast._tag === "Literal"
    ? [String(ast.literal)]
    : ast._tag === "Union"
      ? ast.types.flatMap(literalsOf)
      : [];

/** The tag and the known tags of the items of a forward compatible array. */
function unknownTags(union: SchemaAST.AST, prefix: ReadonlyArray<string>) {
  if (union._tag !== "Union") throw new Error("A filtered array without a union");
  const unknown = union.types.find((member) => hasSource(member, UNKNOWN_MEMBER));
  const struct = unknown === undefined ? undefined : encodedSide(unknown);
  if (struct?._tag !== "Objects") throw new Error("A filtered array without an unknown member");
  const tag = String(struct.propertySignatures[0]!.name);
  const known = union.types.flatMap((member) =>
    member === unknown || member._tag !== "Objects"
      ? []
      : member.propertySignatures
          .filter((property) => property.name === tag)
          .flatMap((property) => literalsOf(property.type)),
  );
  return { path: [...prefix, tag], known };
}

/** The fallback members of a union refuse the kinds its other members name. */
function registerKnownKinds(members: ReadonlyArray<SchemaAST.AST>) {
  const isFallback = (member: SchemaAST.AST) =>
    KIND_FALLBACKS.some((source) => hasSource(member, source));
  if (!members.some(isFallback)) return;
  const kindOf = (member: SchemaAST.AST) => {
    const struct = encodedSide(member);
    return struct._tag === "Objects"
      ? struct.propertySignatures.find((property) => property.name === "kind")?.type
      : undefined;
  };
  const known = members
    .filter((member) => !isFallback(member))
    .flatMap((member) => {
      const kind = kindOf(member);
      return kind === undefined ? [] : literalsOf(kind);
    });
  for (const member of members.filter(isFallback)) {
    const kind = kindOf(member);
    for (const type of kind?._tag === "Union" ? kind.types : kind === undefined ? [] : [kind]) {
      for (const check of type.checks ?? []) custom.set(check, { t: "notOneOf", v: known });
    }
  }
}

/** What a missing property decodes to, and whether `null` decodes to it too. */
function defaultOf(property: SchemaAST.PropertySignature) {
  const codec = Schema.Struct({ value: Schema.make(property.type) });
  const roundTrip = (input: unknown): { value?: unknown } | undefined => {
    try {
      return Schema.encodeUnknownSync(codec)(Schema.decodeUnknownSync(codec)(input)) as any;
    } catch {
      return undefined;
    }
  };
  const missing = roundTrip({});
  if (missing === undefined || !("value" in missing) || missing.value === undefined) {
    return undefined;
  }
  const nulled = roundTrip({ value: null });
  return {
    v: missing.value,
    null: JSON.stringify(nulled?.value) === JSON.stringify(missing.value),
  };
}

function shape(ast: SchemaAST.AST, exporter: Exporter): TableNode | undefined {
  // A decoding default reads into the type side, which has no JSON forms of its own.
  if (ast._tag === "Undefined") return { t: "null" };
  if (ast._tag === "Declaration") {
    const id = (ast.annotations?.representation as { id?: string } | undefined)?.id;
    if (id === "effect/schema/DateTimeUtc") return { t: "dateTime", of: { t: "string" } };
  }
  switch (ast._tag) {
    case "Suspend":
      return exporter.ref(ast.thunk());
    case "Union": {
      const members = ast.types.filter(
        (member) => !hasSource(member, UNKNOWN_MEMBER) && !hasSource(member, UNKNOWN_ELEMENT),
      );
      registerKnownKinds(members);
      const union = { t: "union", of: members.map((member) => exporter.node(member)) };
      // The notification sources this build names are sent in their older form.
      return members.some((member) => hasSource(member, LEGACY_SUBAGENT))
        ? { t: "then", of: union, op: "notificationWire" }
        : union;
    }
    case "Objects":
      return {
        t: "object",
        props: ast.propertySignatures.map((property) => {
          if (typeof property.name !== "string") throw new Error("Symbol property");
          const optional = property.type.context?.isOptional === true;
          const node = exporter.node(property.type);
          const fallback = defaultOf(property);
          return fallback === undefined
            ? [property.name, optional, node]
            : [property.name, true, node, fallback];
        }),
        index: ast.indexSignatures.map((index) => exporter.node(index.type)),
      };
  }
  return undefined;
}

function applyLink(
  link: SchemaAST.Link,
  target: SchemaAST.AST,
  from: () => TableNode,
  exporter: Exporter,
): TableNode {
  const source = sourceOf(link);
  const checks = () => {
    const list = exporter.checks(target);
    return list.length === 0 ? {} : { checks: list };
  };
  const then = (op: string | undefined, to?: TableNode): TableNode => ({
    t: "then",
    of: from(),
    ...(op === undefined ? {} : { op }),
    ...(to === undefined ? {} : { to }),
  });
  // The ID table is applied around the whole decoder.
  if (source.includes("expandRecordIds(target, ids)")) return exporter.shape(target);
  if (isPassthrough(link)) {
    return target._tag === "Unknown" ? from() : then(undefined, exporter.shape(target));
  }
  if (source.includes("trimAsciiWhitespace(value)")) return { ...then("trimAscii"), ...checks() };
  if (source.includes("trim(value)")) return { ...then("trim"), ...checks() };
  if (source.includes("DateTime.make(s)")) return { t: "dateTime", of: from() };
  if (source.includes("instanceIdSource")) return then("modelSelection", exporter.shape(target));
  if (source.includes("coerceLegacyOptionsObjectToArray")) {
    return then("optionsObject", exporter.shape(target));
  }
  if (source.includes('kind: "background_task",') && source.includes("parentTaskId")) {
    return then("backgroundTask");
  }
  if (source.includes(LEGACY_SUBAGENT)) return from();
  if (source.includes('({ kind: "background_task" })')) {
    return { t: "const", of: from(), v: { kind: "background_task" } };
  }
  if (source.includes("item.event.type")) return { t: "never" };
  if (source.includes("values.filter((value) => value !== undefined)")) {
    const inner = from() as any;
    if (inner.t !== "then" || inner.to?.t !== "array") throw new Error("Unexpected record array");
    return { ...inner, to: { ...inner.to, skip: "failing" }, ...checks() };
  }
  if (source.includes("isUnknownUnionMember")) {
    const inner = link.to;
    if (inner._tag !== "Arrays") throw new Error("A filter that is not over an array");
    const item = inner.rest[0]!;
    const projected = source.includes(".item)");
    const union = !projected
      ? item
      : item._tag === "Objects"
        ? item.propertySignatures.find((property) => property.name === "item")!.type
        : item;
    const node = from() as any;
    if (node.t !== "array") throw new Error("Unexpected filtered array");
    return { ...node, skip: unknownTags(union, projected ? ["item"] : []) };
  }
  // A decoding default or an encoding catch: the target reads the wire form itself.
  if (source.includes("isNotUndefined") || source === "a => a") return exporter.shape(target);
  if (source === "() => undefined") return from();
  if (source === "() => to") {
    if (target._tag !== "Literal") throw new Error("A transformed literal expected");
    return { t: "const", of: from(), v: target.literal };
  }
  if (source.includes("body(self")) {
    const codec = Schema.make(target) as Schema.Codec<unknown, unknown>;
    for (const junk of [{ junk: true }, 5]) {
      try {
        const value = Schema.encodeUnknownSync(codec)(Schema.decodeUnknownSync(codec)(junk));
        return { t: "fallback", of: exporter.shape(target), v: value };
      } catch {
        // Not caught by this schema.
      }
    }
    throw new Error("A decoding middleware that recovers from nothing");
  }
  throw new Error(`Unsupported transformation on ${target._tag}: ${source}`);
}

function encoded(ast: SchemaAST.AST, exporter: Exporter): TableNode {
  const links = ast.encoding!;
  const nodeFrom = (index: number): TableNode => {
    if (index === links.length) throw new Error("No encoded side");
    const link = links[index]!;
    const from = () => (index === links.length - 1 ? exporter.node(link.to) : nodeFrom(index + 1));
    const target = index === 0 ? ast : links[index - 1]!.to;
    return applyLink(link, target, from, exporter);
  };
  const node = nodeFrom(0);
  // The transformations that decode the result through the target have its checks already.
  const checks = exporter.checks(ast);
  return checks.length === 0 || node.checks !== undefined || (node as any).to !== undefined
    ? node
    : { ...node, checks };
}

/** Moves every repeated subtree into a shared definition. */
function share(table: { roots: Record<string, TableNode>; defs: Record<string, TableNode> }) {
  const counts = new Map<string, number>();
  const count = (value: unknown) => {
    if (typeof value !== "object" || value === null) return;
    if ("t" in value) {
      const key = JSON.stringify(value);
      const seen = counts.get(key) ?? 0;
      counts.set(key, seen + 1);
      if (seen > 0) return;
    }
    Object.values(value).forEach(count);
  };
  count(table.roots);
  count(table.defs);
  const names = new Map<string, string>();
  const defs: Record<string, TableNode> = {};
  const rewrite = (value: unknown, inline: boolean): unknown => {
    if (typeof value !== "object" || value === null) return value;
    if (Array.isArray(value)) return value.map((item) => rewrite(item, false));
    // `v` holds wire values, not nodes.
    const walk = () =>
      Object.fromEntries(
        Object.entries(value).map(([key, item]) => [
          key,
          key === "v" ? item : rewrite(item, false),
        ]),
      );
    if (!("t" in value) || inline) return walk();
    const key = JSON.stringify(value);
    if (key.length < 120 || (counts.get(key) ?? 0) < 2) return walk();
    let name = names.get(key);
    if (name === undefined) {
      name = `Shared#${names.size + 1}`;
      names.set(key, name);
      defs[name] = walk() as TableNode;
    }
    return { t: "ref", name };
  };
  const roots = Object.fromEntries(
    Object.entries(table.roots).map(([name, node]) => [name, rewrite(node, false) as TableNode]),
  );
  for (const [name, node] of Object.entries(table.defs)) {
    defs[name] = rewrite(node, true) as TableNode;
  }
  return { roots, defs };
}

export function generate(): string {
  const exporter = createExporter({ encoded, check: exportCheck, shape });
  const table: { roots: Record<string, TableNode>; defs: Record<string, TableNode> } = {
    roots: {},
    defs: exporter.defs,
  };
  for (const [name, schema] of roots)
    table.roots[name] = exporter.node(Schema.toCodecJson(schema).ast);
  exporter.drain();
  return `${JSON.stringify(share(table))}\n`;
}

if (import.meta.main) {
  const json = generate();
  if (process.argv.includes("--check")) {
    const current = NodeFS.existsSync(OUTPUT) ? NodeFS.readFileSync(OUTPUT, "utf8") : "";
    if (current !== json) {
      console.error(`${OUTPUT} is out of date; run: node scripts/export-rust-thread-decode.ts`);
      process.exit(1);
    }
  } else {
    NodeFS.writeFileSync(OUTPUT, json);
    console.log(`Wrote ${OUTPUT}: ${json.length} bytes`);
  }
}
