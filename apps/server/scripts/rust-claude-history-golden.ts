// @effect-diagnostics nodeBuiltinImport:off globalConsole:off processEnv:off - Records what the Agent SDK reads from made-up settings and sessions of Claude Code, for ortresd without Node.
import { goldenHome, requireGoldenPath } from "./rust-golden-home.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as DateTime from "effect/DateTime";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-claude-history-golden.ts <output.json>");
const output = NodePath.resolve(target);

const config = requireGoldenPath(NodePath.join(goldenHome, "config"));
const repo = requireGoldenPath(NodePath.join(goldenHome, "repo"));
process.env.CLAUDE_CONFIG_DIR = config;
const { runClaudeHistoryOperation } = await import("../src/claudeHistoryWorker.ts");

type Files = Readonly<Record<string, unknown>>;

const reset = (files: Files) => {
  for (const folder of [config, repo]) {
    NodeFS.rmSync(folder, { recursive: true, force: true });
    NodeFS.mkdirSync(folder, { recursive: true });
  }
  for (const [name, contents] of Object.entries(files)) {
    const path = requireGoldenPath(NodePath.join(goldenHome, name));
    NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
    NodeFS.writeFileSync(path, typeof contents === "string" ? contents : JSON.stringify(contents));
  }
};

interface ResolvedSettings {
  readonly effective: Readonly<Record<string, unknown>>;
  readonly sources: ReadonlyArray<{ readonly source: string; readonly settings: unknown }>;
}

/** The SDK keeps the settings that it read, so each case has a process of its own. */
const settings = (files: Files, options: Readonly<Record<string, unknown>> = {}) => {
  reset(files);
  const asked = { cwd: repo, settingSources: ["user", "project", "local"], ...options };
  const worker = NodePath.join(import.meta.dirname, "../src/claude-history-worker.ts");
  const answer = NodeChildProcess.execFileSync(
    process.execPath,
    ["--experimental-strip-types", worker, "resolveSettings", "none", JSON.stringify(asked)],
    { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] },
  );
  const { effective, sources } = JSON.parse(answer) as ResolvedSettings;
  return {
    files,
    options,
    effective,
    sources: sources.map(({ source, settings: read }) => ({ source, settings: read })),
  };
};

const USER = "config/settings.json";
const PROJECT = "repo/.claude/settings.json";
const LOCAL = "repo/.claude/settings.local.json";
const user = (contents: unknown) => settings({ [USER]: contents });
const managed = (serverManagedSettings: unknown, files: Files = {}) =>
  settings(files, { serverManagedSettings });

const settingsCases = () => [
  settings({}),
  settings({
    [USER]: {
      env: { A: "1", ANTHROPIC_MODEL: "user" },
      availableModels: ["a", "b"],
      modelOverrides: { x: "1" },
      permissions: { allow: ["Read"] },
      subagentPromptCacheTtl: "5m",
      fallbackModel: ["a"],
      enabledPlugins: { "a@b": true },
    },
    [PROJECT]: {
      env: { B: "2", ANTHROPIC_MODEL: "project" },
      availableModels: ["b", "c"],
      modelOverrides: { y: "2" },
      permissions: { allow: ["Read", "Bash"] },
      fallbackModel: ["b"],
      enabledPlugins: { "c@d": false },
    },
    [LOCAL]: {
      env: { ANTHROPIC_MODEL: "local" },
      subagentPromptCacheTtl: "1h",
      permissions: { disableBypassPermissionsMode: "disable" },
    },
  }),
  settings({ [USER]: { model: "a" }, [LOCAL]: { model: "b" } }, { settingSources: ["local"] }),
  settings({ [USER]: { model: "a" } }, { settingSources: ["project", "local"] }),
  settings({ [USER]: "{broken", [PROJECT]: { model: "haiku" } }),
  settings({ [USER]: '{"model":"a",}', [PROJECT]: "", [LOCAL]: "[]" }),
  user('{"model":"a" // no comments\n}'),
  user('\uFEFF{"model":"a"}'),
  user({ $schema: "s", future: { z: 1 }, model: "a" }),
  user({ model: 3, env: { A: "x" } }),
  user({ model: null, env: { A: "x" } }),
  user({ env: { ANTHROPIC_MODEL: 5, B: true, C: null, D: 1.5 } }),
  user({ env: { A: {} }, model: "a" }),
  user({ env: { A: ["x"] }, model: "a" }),
  user({ env: null, model: "a" }),
  user({ env: [], model: "a" }),
  user({ permissions: { disableBypassPermissionsMode: "yes" }, model: "a" }),
  user({ permissions: { disableBypassPermissionsMode: false }, model: "a" }),
  user({ permissions: { disableAutoMode: "yes" }, model: "a" }),
  user({ permissions: { disableAutoMode: "disable" }, disableAutoMode: "disable" }),
  user({ disableAutoMode: false, model: "a" }),
  user({ permissions: null, model: "a" }),
  user({ permissions: { allow: "Read" }, model: "a" }),
  user({ permissions: { allow: ["Read", 3], future: 1 }, model: "a" }),
  user({ availableModels: "a", model: "a" }),
  user({ availableModels: ["a", 3], model: "a" }),
  user({ availableModels: [], model: "a" }),
  user({ modelOverrides: { x: 3 }, model: "a" }),
  user({ modelOverrides: [], model: "a" }),
  user({ subagentPromptCacheTtl: "9m", model: "a" }),
  managed({}, { "config/remote-settings.json": { model: "cached" } }),
  settings({ "config/remote-settings.json": { model: "cached" }, [USER]: { env: { A: "u" } } }),
  managed(
    {
      env: { A: "managed" },
      availableModels: ["m"],
      permissions: { allow: ["Bash"], disableBypassPermissionsMode: "disable" },
      model: "managed",
    },
    {
      [USER]: { env: { A: "u", B: "u" }, availableModels: ["u"], permissions: { allow: ["Read"] } },
      [LOCAL]: { model: "local" },
    },
  ),
  managed({ availableModels: [] }, { [USER]: { availableModels: ["u"] } }),
  managed({ model: 4, availableModels: "q", disableAutoMode: "x" }),
  managed({ disableAutoMode: false }),
  managed({ disableAutoMode: null, model: null }, { [USER]: { model: "u" } }),
  managed({ permissions: { disableBypassPermissionsMode: "x", disableAutoMode: 1 } }),
  managed({ permissions: { disableBypassPermissionsMode: null } }),
  managed({ permissions: "x", model: "a" }),
  managed({ availableModels: ["a", 3], modelOverrides: { x: 3, y: "1" }, model: "a" }),
  managed({ env: { A: 1, B: {} }, model: "a" }),
  managed({ env: "x", model: "a" }),
  managed({ managedSourcesBehavior: "merge" }),
];

const SESSION = "aaaaaaaa-0000-4000-8000-000000000000";
const id = (n: number) => `bbbbbbbb-0000-4000-8000-${String(n).padStart(12, "0")}`;

interface Extra {
  readonly [key: string]: unknown;
}
let seconds = 0;
/** Entry `n` after entry `parent`, a second later than the entry before. */
const entry = (type: string, n: number, parent: number | null, extra: Extra = {}) => ({
  type,
  uuid: id(n),
  parentUuid: parent === null ? null : id(parent),
  sessionId: SESSION,
  isSidechain: false,
  timestamp: DateTime.formatIso(DateTime.makeUnsafe(Date.UTC(2026, 9, 1) + ++seconds * 1000)),
  ...(type === "user" ? { message: { role: "user", content: `message ${n}` } } : {}),
  ...(type === "assistant"
    ? {
        message: {
          role: "assistant",
          id: `msg_${n}`,
          model: "claude-haiku-4-5",
          content: [{ type: "text", text: `message ${n}` }],
        },
      }
    : {}),
  ...extra,
});
const ask = (n: number, parent: number | null, extra?: Extra) => entry("user", n, parent, extra);
const reply = (n: number, parent: number | null, extra?: Extra) =>
  entry("assistant", n, parent, extra);
/** One of the lines that Claude Code writes for a reply that calls several tools at once. */
const call = (n: number, parent: number, extra: Extra = {}) =>
  reply(n, parent, {
    message: {
      role: "assistant",
      id: "msg_parallel",
      model: "claude-haiku-4-5",
      content: [{ type: "tool_use", id: `tool_${n}`, name: "Read", input: {} }],
    },
    ...extra,
  });
const result = (n: number, parent: number) =>
  ask(n, parent, {
    message: {
      role: "user",
      content: [{ type: "tool_result", tool_use_id: `tool_${parent}`, content: "ok" }],
    },
  });
const compacted = (n: number, metadata: Extra = {}) =>
  entry("system", n, null, {
    subtype: "compact_boundary",
    compactMetadata: { trigger: "auto", ...metadata },
  });
const summary = (n: number, parent: number) => ask(n, parent, { isCompactSummary: true });
const segment = (head: number, anchor: number, tail: number) => ({
  preservedSegment: { headUuid: id(head), anchorUuid: id(anchor), tailUuid: id(tail) },
});
const preserved = (anchor: number, uuids: ReadonlyArray<number>) => ({
  preservedMessages: { anchorUuid: id(anchor), uuids: uuids.map(id) },
});
const before = () => [ask(1, null), reply(2, 1)];
const older = () => [...before(), ask(6, 2), reply(7, 6)];
const lateResult = result(5, 3);

const sessions: Readonly<Record<string, () => ReadonlyArray<unknown>>> = {
  nothing: () => [],
  "no messages": () => [{ type: "summary", summary: "s", leafUuid: id(2) }],
  "a conversation": () => [
    { type: "summary", summary: "s", leafUuid: id(2) },
    { type: "file-history-snapshot", messageId: id(1), snapshot: {} },
    ...before(),
    ask(3, 2),
    reply(4, 3),
  ],
  "broken lines": () => ["{broken", ask(1, null), "", "[]", "null", "3", reply(2, 1)],
  "a line without an id": () => [
    { type: "user", message: { role: "user", content: "x" } },
    ask(1, null),
  ],
  "a line without a message": () => [ask(1, null), { ...reply(2, 1), message: undefined }],
  "a line without a time and session": () => [
    { ...ask(1, null), timestamp: undefined, sessionId: undefined },
  ],
  "a prompt sent again": () => [...before(), ask(3, 2), ask(4, 2)],
  "an older branch goes on": () => [...before(), ask(3, 2), ask(4, 2), reply(5, 3)],
  "the longer branch is older": () => [...before(), ask(3, 2), reply(5, 3), ask(4, 2)],
  "times that disagree with the order": () => [
    ask(1, null),
    ask(3, 1, { timestamp: "2030-01-01T00:00:00.000Z" }),
    ask(2, 1, { timestamp: "2020-01-01T00:00:00.000Z" }),
  ],
  "two conversations": () => [...before(), ask(3, null), reply(4, 3)],
  "a parent that is gone": () => [...before(), ask(4, 3), reply(5, 4)],
  "a circle": () => [ask(1, 2), reply(2, 1)],
  "the same id twice": () => [...before(), ask(3, 2), reply(2, 1)],
  "a subagent inside": () => [
    ...before(),
    ask(3, 2, { isSidechain: true }),
    reply(4, 3, { isSidechain: true }),
  ],
  "a subagent of its own": () => [
    ...before(),
    ask(3, null, { isSidechain: true }),
    reply(4, 3, { isSidechain: true }),
  ],
  "only a subagent": () => [ask(1, null, { isSidechain: true })],
  "a teammate last": () => [...before(), ask(3, 2, { teamName: "team" })],
  "a teammate between": () => [ask(1, null), ask(2, 1, { teamName: "team" }), reply(3, 2)],
  "hidden prompts": () => [
    ask(1, null),
    ask(2, 1, { isMeta: true }),
    reply(3, 2),
    ask(4, 3, { isMeta: true }),
  ],
  "a hidden prompt on another branch": () => [...before(), ask(3, 2), ask(4, 2, { isMeta: true })],
  "a hidden reply": () => [ask(1, null), reply(2, 1, { isMeta: true }), ask(3, 2)],
  "a notice last": () => [...before(), entry("system", 3, 2, { subtype: "turn_duration" })],
  "a notice on another branch": () => [
    ...before(),
    ask(3, 2),
    entry("system", 4, 2, { subtype: "informational" }),
  ],
  "notices, files and progress between": () => [
    ask(1, null),
    entry("system", 2, 1, { subtype: "informational" }),
    entry("attachment", 3, 2, { attachment: {} }),
    entry("progress", 4, 3),
    reply(5, 4),
    entry("attachment", 6, 5, { attachment: {} }),
  ],
  "an unknown kind between": () => [ask(1, null), entry("future", 2, 1), reply(3, 2)],
  "a failed request": () => [
    ask(1, null),
    reply(2, 1, {
      isApiErrorMessage: true,
      message: { role: "assistant", model: "<synthetic>", content: [{ type: "text", text: "e" }] },
    }),
  ],
  "an interrupted turn": () => [
    ...before(),
    ask(3, 2, {
      message: {
        role: "user",
        content: [{ type: "text", text: "[Request interrupted by user]" }],
      },
    }),
  ],
  "tools at once": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2),
    result(4, 2),
    result(5, 3),
    reply(6, 5),
  ],
  "tools at once, the later result first": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2),
    result(5, 3),
    result(4, 2),
    reply(6, 4),
  ],
  "tools at once, the skipped result last": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2),
    result(5, 3),
    result(4, 2),
    reply(6, 5),
  ],
  "tools at once, results out of order": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2),
    { ...lateResult, uuid: id(7), parentUuid: id(2), timestamp: "2027-01-02T00:00:00.000Z" },
    { ...lateResult, uuid: id(4), parentUuid: id(2), timestamp: "2027-01-01T00:00:00.000Z" },
    { ...lateResult, timestamp: "2027-01-03T00:00:00.000Z" },
    reply(6, 5),
  ],
  "three tools at once": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2),
    call(8, 3),
    result(4, 2),
    result(5, 3),
    result(9, 8),
    reply(6, 4),
  ],
  "a tool still runs": () => [ask(1, null), call(2, 1), call(3, 2), result(4, 2)],
  "one call with two results": () => [
    ask(1, null),
    call(2, 1),
    result(4, 2),
    result(5, 2),
    reply(6, 5),
  ],
  "a prompt after one of the calls": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2),
    ask(5, 3),
    result(4, 2),
  ],
  "a call of a subagent": () => [
    ask(1, null),
    call(2, 1),
    call(3, 2, { isSidechain: true }),
    result(4, 2),
  ],
  "replies without an id": () => [
    ask(1, null),
    reply(2, 1, { message: { role: "assistant", content: [] } }),
    reply(3, 2, { message: { role: "assistant", content: [] } }),
    ask(4, 2),
  ],
  compacted: () => [...older(), compacted(3), summary(4, 3), reply(5, 4)],
  "compacted, then back": () => [...before(), compacted(3), summary(4, 3), ask(5, 2)],
  "a kept part": () => [...older(), compacted(3, segment(6, 4, 7)), summary(4, 3), ask(5, 7)],
  "a kept part, next after the summary": () => [
    ...older(),
    compacted(3, segment(6, 4, 7)),
    summary(4, 3),
    ask(5, 4),
  ],
  "a kept part and nothing next": () => [...older(), compacted(3, segment(6, 4, 7)), summary(4, 3)],
  "a kept part without a summary": () => [...older(), compacted(3, segment(6, 3, 7)), ask(5, 3)],
  "a kept part that is gone": () => [
    ...before(),
    ask(6, 2),
    compacted(3, segment(6, 4, 7)),
    summary(4, 3),
    ask(5, 4),
  ],
  "a kept part, then compacted": () => [
    ...older(),
    compacted(3, segment(6, 4, 7)),
    summary(4, 3),
    ask(5, 7),
    compacted(8),
    summary(9, 8),
    ask(10, 9),
  ],
  "a kept part twice": () => [
    ...older(),
    compacted(3, segment(6, 4, 7)),
    summary(4, 3),
    ask(5, 7),
    compacted(8, segment(5, 9, 5)),
    summary(9, 8),
    ask(10, 9),
  ],
  "a kept part twice, back to the first": () => [
    ...older(),
    compacted(3, segment(6, 4, 7)),
    summary(4, 3),
    ask(5, 4),
    compacted(8, segment(5, 9, 5)),
    summary(9, 8),
    ask(10, 4),
  ],
  "kept messages": () => [...older(), compacted(3, preserved(4, [6, 7])), summary(4, 3), ask(5, 4)],
  "one kept message": () => [...older(), compacted(3, preserved(4, [7])), summary(4, 3), ask(5, 4)],
  "kept messages with a gap": () => [
    ...older(),
    compacted(3, preserved(4, [1, 7])),
    summary(4, 3),
    ask(5, 4),
  ],
  "no kept messages": () => [...older(), compacted(3, preserved(4, [])), summary(4, 3), ask(5, 4)],
  "a kept message that is gone": () => [
    ...older(),
    compacted(3, preserved(4, [6, 99])),
    summary(4, 3),
    ask(5, 4),
  ],
};

const read = async (sessionId: string, options: Readonly<Record<string, unknown>>) =>
  runClaudeHistoryOperation("getSessionMessages", sessionId, JSON.stringify(options));

const messages = async (name: string, lines: ReadonlyArray<unknown>) => {
  const text = lines.map((line) => (typeof line === "string" ? line : JSON.stringify(line)));
  reset({ [`config/projects/-repo/${SESSION}.jsonl`]: text.map((line) => `${line}\n`).join("") });
  return { name, lines: text, messages: await read(SESSION, { dir: "/repo" }) };
};

const lookup = async (
  folder: string,
  options: Readonly<Record<string, unknown>>,
  sessionId = SESSION,
) => {
  reset({ [`config/projects/${folder}/${SESSION}.jsonl`]: JSON.stringify(ask(1, null)) });
  const found = (await read(sessionId, options)) as ReadonlyArray<unknown>;
  return { folder, options, sessionId, found: found.length === 1 };
};

const recordedSettings = settingsCases();
const recordedSessions = [];
for (const [name, lines] of Object.entries(sessions)) {
  recordedSessions.push(await messages(name, lines()));
}
const lookups = [
  await lookup("-repo", {}),
  await lookup("-repo", { dir: "/repo" }),
  await lookup("C--My-dir-a-b-c", { dir: "C:\\My dir\\a_b.c" }),
  await lookup("-r---", { dir: "/r\u00E9\u{1F600}" }),
  await lookup("-repo", {}, "not-an-id"),
  await lookup("-repo", {}, `../-repo/${SESSION}`),
];
reset({});
const missing = await read(SESSION, { dir: "/repo" });

NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(
  output,
  `${JSON.stringify(
    { session: SESSION, settings: recordedSettings, sessions: recordedSessions, lookups, missing },
    null,
    2,
  )}\n`,
);
console.log(
  `Recorded ${recordedSettings.length} settings, ${recordedSessions.length} sessions, ${lookups.length} lookups`,
);
