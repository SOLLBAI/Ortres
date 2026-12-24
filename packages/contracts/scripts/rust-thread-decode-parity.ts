// Writes rust/fixtures/thread_decode/cases.json: inputs with what the real Effect Schema codecs
// make of them, for the Rust test `thread_decode`. A case without `output` is refused. Inputs are
// sampled from rust/schema/thread-decode.json, then damaged at random, plus the written cases
// below. Every value is made up.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import { roots } from "./export-rust-thread-decode.ts";

type Json =
  | null
  | boolean
  | number
  | string
  | ReadonlyArray<Json>
  | { readonly [key: string]: Json };
type TableNode = { readonly t: string; readonly [key: string]: any };
type Root = (typeof roots)[number][0];

const RUST = NodePath.join(import.meta.dirname, "../../../rust");
const OUTPUT = NodePath.join(RUST, "fixtures/thread_decode/cases.json");
const table = JSON.parse(
  NodeFS.readFileSync(NodePath.join(RUST, "schema/thread-decode.json"), "utf8"),
) as { roots: Record<string, TableNode>; defs: Record<string, TableNode> };

let seed = 20261224;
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

const STRINGS = ["a", "text", "item-1", " padded ", "é😀", "0"];
const ODD_STRINGS = ["", "  ", "x y", "A_b-1", "\u00a0z\ufeff"];
const DATES = [
  "2026-01-02T03:04:05.000Z",
  "2026-01-02T03:04:05+02:00",
  "2026-01-02T03:04:05.1234-0530",
  "2026-01-02 03:04",
  "2026-01-02",
  "2026-01",
  "Fri, 02 Jan 2026 03:04:05 GMT",
  "January 2, 2026 (noon) 12:00",
];
const BY_PATTERN: Record<string, readonly [string, string]> = {
  "^[a-zA-Z][a-zA-Z0-9_-]*$": ["codex_work", "1bad"],
  "^[a-z][a-z0-9-]*$": ["acp-agent", "Upper"],
  "^(?!(?:con|prn|aux|nul|com\\d|lpt\\d)$)[a-z0-9](?:[a-z0-9-]{0,47})$": ["work-1", "com1"],
  "^[a-z0-9_-]+$": ["File_1-a", "a b"],
  "^image\\/": ["IMAGE/png", "text/plain"],
  "^data:image\\/png;base64,": ["data:image/png;base64,AA==", "data:image/jpeg;base64,AA=="],
  "^(?!(?:image|file)$)": ["folder", "image"],
  "^[a-z][a-z0-9-]{0,39}$": ["custom-kind", "Custom"],
  "^(?!(?:image|file|terminal|element|preview-annotation|review-comment|mention|skill|thread|environment|response)$)":
    ["custom-kind", "thread"],
  "^[A-Za-z0-9._-]+$": ["app.one_2", "a/b"],
};

const deref = (node: TableNode): TableNode =>
  node.t === "ref" ? deref(table.defs[node.name]!) : node;

const randomJson = (depth: number): Json => {
  const kind = depth > 2 ? int(4) : int(6);
  if (kind === 0) return null;
  if (kind === 1) return chance(0.5);
  if (kind === 2) return pick([0, 1, -1, 1.5, 2 ** 53]);
  if (kind === 3) return pick(STRINGS);
  if (kind === 4) return Array.from({ length: int(3) }, () => randomJson(depth + 1));
  return Object.fromEntries(
    Array.from({ length: int(3) }, () => [pick(STRINGS), randomJson(depth + 1)]),
  );
};

/** How full the samples are: the chance to keep an optional member. */
let keep = 0.5;

function sample(node: TableNode, depth: number, checks: ReadonlyArray<TableNode> = []): Json {
  const all = [...checks, ...((node.checks ?? []) as ReadonlyArray<TableNode>)];
  const has = (t: string) => all.find((check) => check.t === t);
  switch (node.t) {
    case "ref":
      return sample(table.defs[node.name]!, depth, all);
    case "then": {
      if (node.to !== undefined && !["notificationWire", "backgroundTask"].includes(node.op)) {
        return sample(node.to, depth, all);
      }
      return sample(node.of, depth, all);
    }
    case "const":
    case "fallback":
      return sample(node.of, depth, all);
    case "dateTime":
      return chance(0.6) ? DATES[0]! : pick(DATES);
    case "string": {
      const notOneOf = has("notOneOf")?.v as ReadonlyArray<string> | undefined;
      if (notOneOf !== undefined) return chance(0.8) ? "from-a-newer-build" : pick(notOneOf);
      const pattern = has("pattern");
      if (pattern !== undefined) return BY_PATTERN[pattern.v]![chance(0.9) ? 0 : 1];
      return chance(0.95) ? pick(STRINGS) : pick(ODD_STRINGS);
    }
    case "number": {
      const lower = (has("gte")?.v ?? 0) as number;
      return chance(0.95) ? lower + pick([0, 1, 2, 3]) : pick([-1, 1.5, 1e21]);
    }
    case "boolean":
      return chance(0.5);
    case "null":
    case "never":
      return null;
    case "unknown":
    case "json":
      return randomJson(depth);
    case "literal":
      return node.v as Json;
    case "union": {
      const members = (node.of as ReadonlyArray<TableNode>).filter(
        (member) => deref(member).t !== "never",
      );
      if (depth > 6) {
        const leaf = members.find((member) =>
          ["null", "literal", "string", "number", "boolean"].includes(deref(member).t),
        );
        if (leaf !== undefined) return sample(leaf, depth + 1, all);
      }
      return sample(pick(members), depth + 1, all);
    }
    case "array": {
      const minimum = (has("minLength")?.v ?? 0) as number;
      const length = Math.max(minimum, depth > 5 ? 0 : chance(keep) ? 1 + int(2) : 0);
      return Array.from({ length }, () => sample(node.items, depth + 1));
    }
    case "object": {
      const result: Record<string, Json> = {};
      for (const [name, optional, type] of node.props as ReadonlyArray<
        [string, boolean, TableNode]
      >) {
        if (optional && !chance(depth > 5 ? keep / 3 : keep)) continue;
        result[name] = sample(type, depth + 1);
      }
      // The members a filter relates to each other.
      for (const [low, high] of [
        ["lineStart", "lineEnd"],
        ["startIndex", "endIndex"],
        ["start", "end"],
      ] as const) {
        if (typeof result[low] === "number" && typeof result[high] === "number" && chance(0.9)) {
          result[high] = (result[low] as number) + 1;
        }
      }
      for (const index of node.index as ReadonlyArray<TableNode>) {
        for (let i = int(3); i > 0; i--)
          result[pick(["k", "extra", "7"])] = sample(index, depth + 1);
      }
      return result;
    }
  }
  throw new Error(`Unknown node ${node.t}`);
}

/** Random structural edits: drop or add keys, swap types, change strings. */
function mutate(value: Json, depth = 0): Json {
  if (Array.isArray(value)) {
    if (value.length > 0 && chance(0.6)) {
      const index = int(value.length);
      return value.map((entry, i) => (i === index ? mutate(entry, depth + 1) : entry));
    }
    return chance(0.5) ? [...value, randomJson(2)] : pick([{}, "x", null]);
  }
  if (value !== null && typeof value === "object") {
    const keys = Object.keys(value);
    const choice = int(8);
    if (choice === 0 && keys.length > 0) {
      const drop = pick(keys);
      return Object.fromEntries(Object.entries(value).filter(([key]) => key !== drop));
    }
    if (choice === 1) return { ...value, [pick(["extra", "0", "_meta"])]: randomJson(2) };
    if (choice === 2 && keys.length > 0) return { ...value, [pick(keys)]: null };
    if (choice <= 6 && keys.length > 0) {
      const key = pick(keys);
      return { ...value, [key]: mutate((value as Record<string, Json>)[key]!, depth + 1) };
    }
    return pick([[], "x", 1, null]);
  }
  if (typeof value === "string") {
    return pick([...STRINGS, ...ODD_STRINGS, 1, null, value.toUpperCase(), `  ${value}\n`]);
  }
  if (typeof value === "number") return pick([0, -1, 1.5, 2 ** 53, "1", null]);
  if (typeof value === "boolean") return pick([!value, "true", 0]);
  return pick(["x", 0, false, {}, []]);
}

const codecs = new Map(
  roots.map(([name, schema]) => {
    const codec = Schema.toCodecJson(schema) as unknown as Schema.Codec<any, unknown>;
    const decode = Schema.decodeUnknownOption(codec);
    const encode = Schema.encodeUnknownOption(codec);
    return [name as string, { decode, encode }];
  }),
);

/** `JSON.parse(JSON.stringify(encode(decode(input))))`, as the relay and its socket do. */
function expected(root: Root, input: Json): unknown {
  const { decode, encode } = codecs.get(root)!;
  const decoded = decode(JSON.parse(JSON.stringify(input))).pipe(
    Option.filter((value: any) => root !== "stream_item" || value.kind !== "unknown-event"),
    Option.flatMap(encode),
  );
  return Option.isSome(decoded) ? JSON.parse(JSON.stringify(decoded.value)) : undefined;
}

interface Case {
  readonly name: string;
  readonly root: Root;
  readonly input: Json;
  readonly output?: unknown;
}
const cases: Array<Case> = [];
const add = (name: string, root: Root, input: Json) => {
  const output = expected(root, input);
  // A copy: some callers go on editing what they passed.
  const copy = JSON.parse(JSON.stringify(input)) as Json;
  cases.push({ name, root, input: copy, ...(output === undefined ? {} : { output }) });
  return output;
};

/** Keeps sampling until the codec takes one, then damages copies of it. */
function cover(name: string, root: Root, make: () => Json, damaged: number, limit = 4000) {
  let accepted: Json | undefined;
  for (const fill of [0.7, 0.3, 0]) {
    keep = fill;
    for (let attempt = 0; attempt < 400 && accepted === undefined; attempt++) {
      const input = make();
      if (JSON.stringify(input).length <= limit && expected(root, input) !== undefined) {
        accepted = input;
      }
    }
    if (accepted !== undefined) break;
  }
  if (accepted === undefined) throw new Error(`No accepted sample for ${name}`);
  add(name, root, accepted);
  for (let i = 0; i < damaged; i++) {
    let input = accepted;
    for (let n = 1 + int(2); n > 0; n--) input = mutate(input);
    add(`${name} damaged ${i}`, root, input);
  }
}

const member = (node: TableNode, name: string): TableNode => {
  const prop = deref(node).props.find((entry: [string]) => entry[0] === name);
  if (prop === undefined) throw new Error(`No member ${name}`);
  return prop[2];
};
/** The members of a union, each with the tags its `type` names. */
function tagged(node: TableNode): Array<{ readonly tag: string; readonly node: TableNode }> {
  const resolved = deref(node);
  if (resolved.t === "then" || resolved.t === "fallback") return tagged(resolved.of);
  if (resolved.t === "union") return resolved.of.flatMap(tagged);
  if (resolved.t !== "object") return [];
  const type = resolved.props.find((entry: [string]) => entry[0] === "type");
  if (type === undefined) return [];
  const literals = (inner: TableNode): Array<string> => {
    const found = deref(inner);
    if (found.t === "literal") return [String(found.v)];
    if (found.t === "union") return found.of.flatMap(literals);
    if (found.t === "then" || found.t === "const") return literals(found.of);
    return [];
  };
  return literals(type[2]).map((tag) => ({ tag, node: resolved }));
}
const withTag = (node: TableNode, tag: string): Json => ({
  ...(sample(node, 2) as Record<string, Json>),
  type: tag,
});

const streamMembers: ReadonlyArray<TableNode> = deref(table.roots.stream_item!).of;
const streamMember = (kind: string) =>
  deref(
    streamMembers.find((node) => {
      const found = deref(node);
      return found.t === "object" && deref(member(found, "kind")).v === kind;
    })!,
  );

const items = tagged(member(table.roots.turn_item!, "item"));
const events = tagged(member(streamMember("event"), "event"));
if (items.length < 10 || events.length < 10) throw new Error("The unions were not found");

for (const { tag, node } of items) {
  cover(`turn item ${tag}`, "turn_item", () => ({ item: withTag(node, tag) }), 3);
}
for (const { tag, node } of events) {
  cover(
    `event ${tag}`,
    "stream_item",
    () => ({ kind: "event", sequence: int(50), event: withTag(node, tag) }),
    3,
    6000,
  );
}

const page = table.roots.history_page!;
const snapshot = streamMember("snapshot");
for (let i = 0; i < 6; i++) {
  cover(`history page ${i}`, "history_page", () => sample(page, 1), 3, 9000);
}
for (let i = 0; i < 4; i++) {
  cover(`snapshot ${i}`, "stream_item", () => sample(snapshot, 1), 3, 16_000);
}

// Written cases.
const accepted = (name: string) => {
  const found = cases.find((entry) => entry.name === name);
  if (found?.output === undefined) throw new Error(`No accepted case ${name}`);
  return found;
};
const clone = <A>(value: A): any => JSON.parse(JSON.stringify(value));

add("synchronized", "stream_item", { kind: "synchronized", extra: 1 });
add("unknown item kind", "stream_item", { kind: "from-a-newer-build" });
add("unknown event type", "stream_item", {
  kind: "event",
  sequence: 4,
  event: { type: "from.a.newer.build", payload: { a: 1 } },
});
add("known event type that does not decode", "stream_item", {
  kind: "event",
  sequence: 4,
  event: { type: items.length > 0 ? events[0]!.tag : "" },
});
add("empty turn item", "turn_item", { item: null });
add("unknown turn item type", "turn_item", { item: { type: "from_a_newer_build", id: "a" } });
for (const value of [null, [], "x", 1, {}]) {
  add(`history page of ${JSON.stringify(value)}`, "history_page", value);
  add(`turn item of ${JSON.stringify(value)}`, "turn_item", value);
}

const userItem = clone(accepted("turn item user_message").input).item;
for (const [name, patch] of [
  [
    "legacy provider and option object",
    {
      modelSelection: {
        provider: "codex",
        model: " m ",
        options: { a: "  x ", b: true, c: 3, " ": "y" },
      },
    },
  ],
  [
    "null options",
    { modelSelection: { instanceId: "codex", model: "m", options: null, extra: 1 } },
  ],
  ["provider beside instance", { modelSelection: { instanceId: "a", provider: "b", model: "m" } }],
] as const) {
  add(`user message with ${name}`, "turn_item", { item: { ...userItem, ...patch } });
}
for (const date of [
  ...DATES,
  "not a date",
  "2026-13-01",
  "2026-01-02T03:04:05 pm-",
  "+002026-01-02",
  "12/31/2026 10:00 EST",
  "",
]) {
  add(`timestamp ${date}`, "turn_item", { item: { ...userItem, updatedAt: date } });
}

const record = (contextId: string, more: Record<string, Json> = {}) => ({
  contextId,
  kind: "custom-kind",
  version: 1,
  payload: { a: 1 },
  label: "Custom",
  ...more,
});
for (const [name, records] of [
  ["unknown record", [record("one")]],
  ["records that do not decode", [record("one"), 5, { kind: "image" }, null]],
  ["repeated context ids", [record("one"), record("one")]],
  ["too many records", Array.from({ length: 201 }, () => 1)],
] as const) {
  add(`user message with ${name}`, "turn_item", {
    item: { ...userItem, context: { version: 1, records: records as Json } },
  });
}

const commandItem = clone(accepted("turn item command_execution").input).item;
for (const source of [
  { kind: "subagent" },
  { kind: "subagent", childThreadId: "thread-2" },
  { kind: "command" },
  { kind: "background_command", extra: 1 },
  { kind: "background_task", work: "subagent", childThreadId: "thread-2" },
  { kind: "from-a-newer-build" },
  {},
]) {
  const itemWithSource = items.find(({ node }) =>
    node.props.some((entry: [string]) => entry[0] === "source"),
  );
  if (itemWithSource === undefined) break;
  const base = clone(accepted(`turn item ${itemWithSource.tag}`).input).item;
  add(`notification source ${JSON.stringify(source)}`, "turn_item", {
    item: { ...base, source },
  });
}
add("command item with extra members", "turn_item", {
  item: { ...commandItem, extra: { deep: [1] } },
});

/** The first accepted sample of a member of the thread shell, patched. */
const projectionCase = clone(accepted("snapshot 0").input);
const providerThreads = events.find(({ tag }) => tag.startsWith("provider-thread."));
if (providerThreads !== undefined) {
  const base = clone(accepted(`event ${providerThreads.tag}`).input);
  for (const [name, task] of [
    [
      "from a newer build",
      { kind: "from-a-newer-build", taskId: " t ", description: "d", command: "c" },
    ],
    ["without a kind", { taskId: "t", parentTaskId: "p", awaited: true }],
    ["monitor", { kind: "monitor", taskId: "t", awaited: true, runId: null }],
    ["with a blank id", { kind: "command", taskId: "  " }],
  ] as const) {
    const input = clone(base);
    input.event.payload.pendingBackgroundTasks = [task];
    add(`background task ${name}`, "stream_item", input);
  }
}

// Unknown members of the snapshot's arrays are dropped, not refused.
const damagedSnapshot = clone(projectionCase);
damagedSnapshot.projection.turnItems = [
  ...(damagedSnapshot.projection.turnItems ?? []),
  { type: "from_a_newer_build", id: "new" },
];
damagedSnapshot.projection.visibleTurnItems = [
  ...(damagedSnapshot.projection.visibleTurnItems ?? []),
  { item: { type: "from_a_newer_build", id: "new" } },
];
add("snapshot with items from a newer build", "stream_item", damagedSnapshot);
// A whole row whose item is from a newer build is dropped like the item itself.
const rows = cases.flatMap((entry) => (entry.output as any)?.projection?.visibleTurnItems ?? []);
if (rows.length === 0) throw new Error("No accepted projected row");
const newerRow = { ...clone(rows[0]), item: { type: "from_a_newer_build", id: "new" } };
const withNewerRow = clone(projectionCase);
withNewerRow.projection.visibleTurnItems = [
  ...(withNewerRow.projection.visibleTurnItems ?? []),
  newerRow,
];
if (add("snapshot with a row from a newer build", "stream_item", withNewerRow) === undefined) {
  throw new Error("The newer row was not dropped");
}

for (const name of ["snapshot 0", "snapshot 1", "history page 0", "history page 1"]) {
  const found = accepted(name);
  const output = add(`${name} asking for an ID table`, found.root, {
    ...(found.input as Record<string, Json>),
    idTable: true,
  });
  if (output === undefined) throw new Error(`No ID table case for ${name}`);
  // What the linked environment sends is that form.
  add(`${name} with an ID table`, found.root, output as Json);
}
const thread = clone(accepted("snapshot 0").input);
thread.idTable = true;
thread.ids = ["only-one"];
thread.projection.thread.id = 0;
add("an ID table index in range", "stream_item", thread);
thread.projection.thread.id = 7;
add("an ID table index out of range", "stream_item", thread);

const seenItems = new Set(
  cases.flatMap((entry) => ((entry.output as any)?.item ? [(entry.output as any).item.type] : [])),
);
const seenEvents = new Set(
  cases.flatMap((entry) =>
    (entry.output as any)?.event ? [(entry.output as any).event.type] : [],
  ),
);
for (const { tag } of items) if (!seenItems.has(tag)) throw new Error(`Uncovered item ${tag}`);
for (const { tag } of events) if (!seenEvents.has(tag)) throw new Error(`Uncovered event ${tag}`);

NodeFS.mkdirSync(NodePath.dirname(OUTPUT), { recursive: true });
const text = `[\n${cases.map((entry) => JSON.stringify(entry)).join(",\n")}\n]\n`;
NodeFS.writeFileSync(OUTPUT, text);
console.log(
  JSON.stringify({
    cases: cases.length,
    accepted: cases.filter((entry) => entry.output !== undefined).length,
    items: items.length,
    events: events.length,
    bytes: text.length,
  }),
);
