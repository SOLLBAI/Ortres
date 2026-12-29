// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real keybindings service makes of made-up files, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  ServerRemoveKeybindingInput,
  ServerUpsertKeybindingInput,
  type KeybindingRule,
} from "@ortres/contracts";
import { DEFAULT_KEYBINDINGS, DEFAULT_RESOLVED_KEYBINDINGS } from "@ortres/shared/keybindings";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../src/config.ts";
import * as Keybindings from "../src/keybindings.ts";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-keybindings-golden.ts <output.json>");
const output = NodePath.resolve(target);

type Json = Record<string, unknown>;
/** `outside` is an edit of the file and what its watcher does then; `null` deletes the file. */
type Step =
  | { readonly upsert: Json }
  | { readonly remove: Json }
  | { readonly outside: string | null };
interface Case {
  readonly name: string;
  readonly file?: string;
  /** The changes to the defaults that were already made once. */
  readonly migrations?: string;
  readonly steps?: ReadonlyArray<Step>;
}

const readUpsert = Schema.decodeUnknownSync(ServerUpsertKeybindingInput);
const readRemove = Schema.decodeUnknownSync(ServerRemoveKeybindingInput);

const file = (entries: ReadonlyArray<unknown>) => JSON.stringify(entries);
const find: KeybindingRule = { key: "mod+shift+y", command: "chat.find" };
const background = {
  command: "composer.sendBackground",
  when: "composerFocus && draftThreadRoute",
};
const alongside = { key: "mod+alt+enter", ...background };
const settled = "composer.sendBackground:mod+enter\n";
const scripts = (count: number) =>
  Array.from({ length: count }, (_, index) => ({
    key: "mod+shift+u",
    command: `script.s${index}.run`,
  }));

const cases: ReadonlyArray<Case> = [
  {
    name: "no file",
    steps: [
      { upsert: find },
      { upsert: find },
      { remove: find },
      { outside: file([find]) },
      { outside: `${file([find])}\n` },
      { outside: "{}" },
      { outside: null },
    ],
  },
  { name: "no file, settled before", migrations: settled },
  { name: "no file, another change made before", migrations: "earlier\n\nearlier\n" },
  { name: "an empty list", file: "[]" },
  { name: "a mark at the start", file: `\u{feff}${file([find])}` },
  { name: "comments", file: `[ // a note\n ${JSON.stringify(find)}, ]` },
  { name: "the defaults", file: file(DEFAULT_KEYBINDINGS), migrations: settled },
  { name: "the defaults, not settled", file: file(DEFAULT_KEYBINDINGS) },
  {
    name: "a default whose shortcut is taken",
    file: file([{ key: "mod+b", command: "chat.find", x: 1 }]),
  },
  { name: "the late default is missing", file: file([alongside]) },
  { name: "the late default was removed", file: file([alongside]), migrations: settled },
  {
    name: "the shortcut of the late default is taken",
    file: file([alongside, { key: "enter+mod", command: "chat.find", when: background.when }]),
  },
  {
    name: "the shortcut of the late default is taken in the same place",
    file: file([alongside, { ...background, key: "mod+enter", command: "chat.find" }]),
  },
  {
    name: "the late default is off",
    file: file([alongside, { ...background, key: "mod+enter", when: "false" }]),
  },
  { name: "little room", file: file(scripts(250)) },
  { name: "little room for the late default", file: file([...scripts(254), alongside]) },
  { name: "no room", file: file(scripts(256)), steps: [{ upsert: find }] },
  { name: "too many", file: file(scripts(260)) },
  ...[
    ["empty", ""],
    ["not JSON", "[ not json"],
    ["an object", "{}"],
    ["a string", '"x"'],
  ].map(([name, text]): Case => ({
    name: `broken: ${name}`,
    file: text!,
    steps: [{ upsert: find }, { remove: find }, { outside: file([find]) }, { upsert: find }],
  })),
  {
    name: "entries that cannot be used",
    file: file([
      null,
      { key: "mod+u", command: "from.later", "10": 1.5, "9": 1e21 },
      { key: "mod+u", command: "chat.find", when: "a &&" },
      { key: "", command: "chat.find" },
      find,
    ]),
    steps: [{ upsert: { key: "mod+u", command: "chat.new" } }, { remove: find }],
  },
];

/** Each default as its place in the list and each made-up script as its number, to keep this short. */
const short = (entries: ReadonlyArray<unknown>, defaults: ReadonlyArray<unknown>) => {
  const known = defaults.map((entry) => JSON.stringify(entry));
  return entries.map((entry) => {
    const place = known.indexOf(JSON.stringify(entry));
    if (place !== -1) return place;
    const number = /"script\.s(\d+)\.run"/.exec(JSON.stringify(entry))?.[1];
    return number === undefined ? entry : `s${number}`;
  });
};
const parsed = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
};
const shortFile = (text: string) => {
  const entries = parsed(text);
  return Array.isArray(entries) && `${JSON.stringify(entries, undefined, 2)}\n` === text
    ? short(entries, DEFAULT_KEYBINDINGS)
    : text;
};
const shown = ({ keybindings, issues }: Keybindings.KeybindingsConfigState) => ({
  keybindings: short(keybindings, DEFAULT_RESOLVED_KEYBINDINGS),
  issues: issues.map((issue) => ({
    ...issue,
    message: issue.message.split("\n")[0]!.slice(0, 80),
  })),
});
const answer = (exit: Exit.Exit<Keybindings.KeybindingsConfigState, unknown>): Json => {
  if (Exit.isSuccess(exit)) return shown(exit.value);
  const error = Cause.squash(exit.cause);
  if (!(error instanceof Error && "detail" in error)) throw error;
  return { error: error.detail };
};

const record = Effect.fn("record")(function* (entry: Case, index: number) {
  const base = requireGoldenPath(NodePath.join(goldenHome, `case-${index}`));
  const path = NodePath.join(base, "userdata", "keybindings.json");
  const migrations = NodePath.join(base, "userdata", "keybindings-migrations");
  NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
  if (entry.file !== undefined) NodeFS.writeFileSync(path, entry.file);
  if (entry.migrations !== undefined) NodeFS.writeFileSync(migrations, entry.migrations);
  const read = (from: string) =>
    NodeFS.existsSync(from) ? NodeFS.readFileSync(from, "utf8") : null;
  const left = () => {
    const text = read(path);
    const file = text === entry.file ? "<as given>" : text === null ? null : shortFile(text);
    return { file, migrations: read(migrations) };
  };
  const layer = Keybindings.layer.pipe(
    Layer.provideMerge(ServerConfig.layerTest(process.cwd(), base)),
    Layer.provideMerge(NodeServices.layer),
    Layer.fresh,
  );
  return yield* Effect.gen(function* () {
    const { keybindingsConfigPath } = yield* ServerConfig.ServerConfig;
    if (NodePath.resolve(keybindingsConfigPath) !== path) {
      throw new Error(`Not ${keybindingsConfigPath}`);
    }
    const service = yield* Keybindings.Keybindings;
    // What `start` does, without its watch, which would tell of each step a second time.
    yield* service.syncDefaultKeybindingsOnStartup;
    yield* service.revalidate;
    const first = { ...answer(yield* Effect.exit(service.getSnapshot)), left: left() };
    // A start after a stop between the write of the file and that of the settled changes.
    if (entry.migrations === undefined) NodeFS.rmSync(migrations, { force: true });
    else NodeFS.writeFileSync(migrations, entry.migrations);
    yield* service.syncDefaultKeybindingsOnStartup;
    const restarted = { ...answer(yield* Effect.exit(service.getSnapshot)), left: left() };
    let changes: Keybindings.KeybindingsChangeEvent[] = [];
    yield* (yield* service.subscribeChanges).pipe(
      Stream.runForEach((change) =>
        Effect.sync(() => {
          changes.push(change);
        }),
      ),
      Effect.forkScoped,
    );
    const results: Json[] = [first];
    for (const step of entry.steps ?? []) {
      changes = [];
      let result: Json;
      if ("upsert" in step) {
        const input = readUpsert(step.upsert);
        result = answer(yield* Effect.exit(service.upsertKeybindingRule(input)));
      } else if ("remove" in step) {
        const input = readRemove(step.remove);
        result = answer(yield* Effect.exit(service.removeKeybindingRule(input)));
      } else {
        yield* service.withExternalWrite(
          Effect.sync(() => {
            if (step.outside === null) NodeFS.rmSync(path);
            else NodeFS.writeFileSync(path, step.outside);
          }),
        );
        result = answer(yield* Effect.exit(service.getSnapshot));
      }
      yield* Effect.sleep("20 millis");
      results.push({ ...result, told: changes.map(shown), left: left() });
    }
    return { ...entry, restarted, results };
  }).pipe(Effect.scoped, Effect.provide(layer));
});

const golden = await Effect.runPromise(Effect.forEach(cases, record));
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(golden, undefined, 2)}\n`);
console.error(`Recorded ${golden.length} cases.`);
