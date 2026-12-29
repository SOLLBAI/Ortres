// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Writes which fields of each request ortresd drops when they are null, and what these schemas do with some of them.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as Schema from "effect/Schema";
import type * as AST from "effect/SchemaAST";
import { toEncoded } from "effect/SchemaAST";

import { WsRpcGroup } from "../src/rpc.ts";

const ORTRESD = NodePath.resolve(
  import.meta.dirname,
  "../../../rust/crates/ortresd/src/socket/direct",
);
/** The one part of a request that holds itself: `children` of an accessibility node. */
const RECURSION = ["children", "[]"];

interface Found {
  readonly dropped: Set<string>;
  readonly kept: Set<string>;
  readonly recursive: Set<string>;
}

const members = (ast: AST.AST): ReadonlyArray<AST.AST> => {
  if (ast._tag === "Union") return ast.types.flatMap(members);
  return ast._tag === "Suspend" ? members(ast.thunk()) : [ast];
};

const takesNull = (ast: AST.AST) =>
  ["Null", "Unknown", "Any"].includes(ast._tag) || (ast._tag === "Literal" && ast.literal === null);

const walk = (
  ast: AST.AST,
  path: ReadonlyArray<string>,
  found: Found,
  above: ReadonlyArray<AST.AST>,
): void => {
  if (above.includes(ast)) {
    found.recursive.add(path.join("."));
    return;
  }
  const within = [...above, ast];
  if (ast._tag === "Suspend") walk(ast.thunk(), path, found, within);
  if (ast._tag === "Union") for (const type of ast.types) walk(type, path, found, within);
  if (ast._tag === "Arrays") {
    for (const item of [...ast.elements, ...ast.rest]) walk(item, [...path, "[]"], found, within);
  }
  if (ast._tag === "Objects") {
    for (const property of ast.propertySignatures) {
      const at = [...path, String(property.name)];
      const types = members(property.type);
      if (types.some(takesNull)) found.kept.add(at.join("."));
      else if (types.some((type) => type._tag === "Undefined")) found.dropped.add(at.join("."));
      walk(property.type, at, found, within);
    }
    for (const index of ast.indexSignatures) walk(index.type, [...path, "{}"], found, within);
  }
};

const table: Record<string, ReadonlyArray<string>> = {};
const conflicts: Array<string> = [];
const loops = new Set<string>();
const requests = [...WsRpcGroup.requests].toSorted(([left], [right]) => (left < right ? -1 : 1));
for (const [tag, rpc] of requests) {
  const found: Found = { dropped: new Set(), kept: new Set(), recursive: new Set() };
  walk(toEncoded(rpc.payloadSchema.ast), [], found, []);
  const loop = `.${RECURSION.join(".")}`;
  const nodes = [...found.recursive].map((path) => {
    if (!path.endsWith(loop)) throw new Error(`${tag} holds itself at ${path}.`);
    return path.slice(0, -loop.length);
  });
  for (const node of nodes) loops.add(`${tag}:${node}`);
  const paths = [...found.dropped].flatMap((path) => {
    if (found.kept.has(path)) {
      conflicts.push(`${tag}:${path}`);
      return [];
    }
    const node = nodes.find((node) => path.startsWith(`${node}.`));
    return [node === undefined ? path : `${node}.~children${path.slice(node.length)}`];
  });
  if (paths.length > 0) table[tag] = paths.toSorted();
}

const codec = (tag: string) => {
  const rpc = WsRpcGroup.requests.get(tag);
  if (rpc === undefined) throw new Error(`There is no ${tag}.`);
  return Schema.toCodecJson(rpc.payloadSchema as Schema.Codec<unknown, unknown>);
};
const node = (state: unknown, children: ReadonlyArray<unknown>) => ({
  role: "button",
  bounds: null,
  state,
  children,
});
const source = {
  kind: "snap-shot",
  capturedAt: "2026-01-01T00:00:00.000Z",
  appName: "Notes",
  windowTitle: "Untitled",
};
const attachment = {
  type: "image",
  name: "a.png",
  mimeType: "image/png",
  sizeBytes: 1,
  dataUrl: "data:image/png;base64,AA==",
};
/** Requests as a client sends them that gave `undefined` for some fields. */
const CASES: ReadonlyArray<readonly [string, unknown]> = [
  ["vcs.listRefs", { cwd: "/a", query: null, limit: 5 }],
  ["server.upsertKeybinding", { key: "mod+k", command: "chat.new", when: null, replace: null }],
  ["terminal.open", { threadId: "t", terminalId: "d", cwd: "/a", worktreePath: null, env: null }],
  [
    "assets.persistChatAttachments",
    {
      threadId: "t",
      messageId: "m",
      attachments: [
        { ...attachment, id: null, source: null },
        {
          ...attachment,
          source: {
            ...source,
            appIdentifier: null,
            accessibility: {
              format: "element-tree",
              coordinateSpace: "captured-image",
              imageSize: { width: 1, height: 1 },
              root: node({ active: null, busy: true }, [
                node({ checked: null, focused: false }, [node({ visible: null }, [])]),
              ]),
              truncated: false,
            },
          },
        },
      ],
    },
  ],
  [
    "orchestration.dispatchCommand",
    {
      type: "thread.create",
      commandId: "c",
      threadId: "t",
      projectId: "p",
      title: "T",
      titleRenamed: null,
      modelSelection: { instanceId: "codex", model: "m" },
      runtimeMode: "full-access",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
      createdBy: "user",
      creationSource: "web",
      agentProfileId: null,
      createdAt: "2026-01-01T00:00:00.000Z",
    },
  ],
  [
    "orchestration.dispatchCommand",
    {
      type: "thread.metadata.update",
      commandId: "c",
      threadId: "t",
      title: null,
      branch: null,
      linkedPullRequest: null,
      agentProfileId: null,
    },
  ],
];
const cases = CASES.map(([tag, sent]) => {
  const taken: unknown = JSON.parse(JSON.stringify(Schema.decodeUnknownSync(codec(tag))(sent)));
  return { tag, sent, taken };
});

const write = (name: string, value: unknown) =>
  NodeFS.writeFileSync(NodePath.join(ORTRESD, name), `${JSON.stringify(value, null, 2)}\n`);
write("optional_fields.json", table);
write("optional_fields_cases.json", cases);
console.log({ methods: Object.keys(table).length, conflicts, loops: [...loops] });
