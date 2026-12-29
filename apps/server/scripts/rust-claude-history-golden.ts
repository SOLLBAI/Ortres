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

const progress = (n: number, parent: number | null) => entry("progress", n, parent);
const notice = (n: number, parent: number | null, subtype = "informational") =>
  entry("system", n, parent, { subtype });
const says = (n: number, parent: number | null, content: unknown) =>
  ask(n, parent, { message: { role: "user", content } });
const text = (...texts: ReadonlyArray<string>) =>
  texts.map((part) => ({ type: "text", text: part }));
const upTo = (n: number) => ({ upToMessageId: id(n) });
const replaced = (sessionId: string, ...replacements: ReadonlyArray<unknown>) => ({
  type: "content-replacement",
  sessionId,
  replacements,
});

type Fork = readonly [
  lines: ReadonlyArray<unknown>,
  options?: { readonly dir?: string; readonly upToMessageId?: string },
];

const forks: Readonly<Record<string, () => Fork>> = {
  "a conversation": () => [
    [
      { type: "summary", summary: "s", leafUuid: id(2) },
      { type: "file-history-snapshot", messageId: id(1), snapshot: {} },
      ask(1, null, { cwd: "/repo", version: "2", gitBranch: "main", slug: "x" }),
      reply(2, 1, { requestId: "r" }),
      ask(3, 2),
      reply(4, 3),
      { type: "last-prompt", lastPrompt: "x", sessionId: SESSION },
    ],
  ],
  nothing: () => [[]],
  "only notes": () => [[{ type: "summary", summary: "s", leafUuid: id(2) }]],
  "only a subagent": () => [[ask(1, null, { isSidechain: true })]],
  "only progress": () => [[progress(1, null)]],
  "only a notice": () => [[notice(1, null)]],
  "up to a reply": () => [[...before(), ask(3, 2), reply(4, 3)], upTo(2)],
  "up to a message that is gone": () => [[...before()], upTo(9)],
  "up to progress": () => [[ask(1, null), progress(2, 1), reply(3, 2)], upTo(2)],
  "up to progress at the start": () => [[progress(1, null), reply(2, 1)], upTo(1)],
  "up to a branch": () => [[...before(), ask(3, 2), ask(4, 2), reply(5, 3)], upTo(4)],
  "up to a subagent": () => [
    [ask(1, null), ask(2, 1, { isSidechain: true }), reply(3, 1)],
    upTo(2),
  ],
  "up to an id that comes twice": () => [
    [...before(), ask(3, 2), reply(2, 1, { again: true })],
    upTo(2),
  ],
  "the same id twice": () => [[...before(), ask(3, 2), reply(2, 1, { again: true })]],
  "notices, files and progress between": () => [
    [
      ask(1, null),
      notice(2, 1),
      progress(3, 2),
      progress(8, 3),
      entry("attachment", 4, 8, { attachment: {} }),
      entry("future", 7, 4),
      ask(5, 4, { isSidechain: true }),
      reply(6, 4),
    ],
  ],
  "an unknown kind between": () => [[ask(1, null), entry("future", 2, 1), reply(3, 2)]],
  "a subagent between": () => [[ask(1, null), ask(2, 1, { isSidechain: true }), reply(3, 2)]],
  "a parent that is gone": () => [[ask(3, 9), reply(4, 3)]],
  "progress after a parent that is gone": () => [[progress(2, 9), reply(4, 2)]],
  "broken lines": () => [
    ["{broken", "", ask(1, null), "[]", "null", "3", { type: "user", message: {} }, reply(2, 1)],
  ],
  "lines without the usual fields": () => [
    [
      ask(1, null, { timestamp: undefined }),
      { type: "user", uuid: id(2), message: { role: "user", content: "x" } },
    ],
  ],
  "half an emoji and odd numbers": () => [
    [
      `{"type":"user","uuid":"${id(1)}","message":{"content":[{"a":"cut \\ud83d","n":1.0,"m":1e21}]}}`,
      reply(2, 1),
    ],
  ],
  "more fields": () => [
    [
      ask(1, null, {
        teamName: "t",
        agentName: "n",
        agentId: "a",
        promptId: "p",
        sourceToolAssistantUUID: id(2),
        sourceToolUseID: "s",
        toolUseResult: { a: 1 },
        forkedFrom: { sessionId: "older" },
        logicalParentUuid: id(2),
        messageId: id(2),
        permissionMode: "default",
        compactMetadata: segment(1, 2, 2),
      }),
      reply(2, 1),
    ],
  ],
  compacted: () => [
    [
      ...before(),
      entry("system", 3, null, {
        subtype: "compact_boundary",
        logicalParentUuid: id(2),
        compactMetadata: { trigger: "auto", ...segment(1, 4, 2) },
      }),
      summary(4, 3),
      reply(5, 4),
    ],
  ],
  "compacted with kept messages": () => [
    [
      ...before(),
      entry("system", 3, null, {
        subtype: "compact_boundary",
        logicalParentUuid: id(9),
        compactMetadata: {
          preservedMessages: { anchorUuid: id(4), uuids: [id(1), id(2)], allUuids: [id(1), id(9)] },
        },
      }),
      summary(4, 3),
    ],
  ],
  "up to a compaction": () => [
    [...before(), compacted(3, segment(1, 4, 2)), summary(4, 3)],
    upTo(3),
  ],
  "shortened results": () => [
    [
      ask(1, null),
      { ...replaced(SESSION, { a: 1 }), agentId: "x" },
      replaced("other", { o: 1 }),
      replaced(SESSION, { b: 1 }, { c: 2 }),
      reply(2, 1),
    ],
    upTo(1),
  ],
  "no shortened results": () => [[ask(1, null), replaced(SESSION)]],
  "a title": () => [
    [
      ask(1, null),
      { type: "custom-title", customTitle: "A" },
      { type: "custom-title", customTitle: "B" },
      { type: "ai-title", aiTitle: "C" },
    ],
  ],
  "a title taken back": () => [
    [
      ask(1, null),
      { type: "custom-title", customTitle: "A" },
      { type: "custom-title", customTitle: "" },
      { type: "ai-title", aiTitle: "C" },
      { type: "ai-title", aiTitle: "D" },
    ],
  ],
  "no prompt": () => [[reply(1, null)]],
  "hidden prompts first": () => [
    [ask(1, null, { isMeta: true }), summary(2, 1), says(3, 2, "real")],
  ],
  "a prompt after the end of the copy": () => [[reply(1, null), says(2, 1, "later")], upTo(1)],
  "a result first": () => [
    [result(1, 9), says(2, 1, [...text("with"), { type: "tool_result" }]), says(3, 2, "later")],
  ],
  "a stop first": () => [
    [
      says(1, null, text("[Request interrupted by user for tool use]")),
      says(2, 1, "[Request interrupted"),
    ],
  ],
  "a command first": () => [
    [says(1, null, "<command-name>/one</command-name>\n<command-args>a</command-args>"), ask(2, 1)],
  ],
  "only commands": () => [
    [
      says(1, null, "x <command-name>/one</command-name>"),
      says(2, 1, "<command-name>/two</command-name>"),
    ],
  ],
  "a shell command first": () => [
    [says(1, null, "x <bash-input>ls -a\n b</bash-input>"), ask(2, 1)],
  ],
  "a reminder first": () => [
    [
      says(1, null, "  <system-reminder>x</system-reminder>"),
      says(2, 1, "<x-y z"),
      says(3, 2, "<a"),
    ],
  ],
  "a capital tag": () => [[says(1, null, "<Big>x</Big>")]],
  "a reminder and a prompt at once": () => [
    [says(1, null, [{ type: "image" }, ...text("<b>x</b>", "", " a\r\nb\n\tc ")])],
  ],
  "a prompt of 200 letters": () => [[says(1, null, "x".repeat(200))]],
  "a longer prompt": () => [[says(1, null, `${"x".repeat(199)} y`)]],
  "a prompt of emojis": () => [[says(1, null, "\u{1F600}".repeat(101))]],
};

/** Names what each run makes anew, so that two runs give the same text. */
const settled = (copy: string, source: string, sessionId: string) => {
  let named = copy.replaceAll(sessionId, "<session>");
  for (const line of copy.trimEnd().split("\n")) {
    const { uuid, timestamp, forkedFrom } = JSON.parse(line) as {
      readonly uuid: string;
      readonly timestamp?: string;
      readonly forkedFrom?: { readonly messageUuid: string };
    };
    const from = forkedFrom?.messageUuid.slice(-2);
    named = named.replaceAll(uuid, from === undefined ? "<new>" : `<copy of ${from}>`);
    if (timestamp !== undefined && !source.includes(timestamp)) {
      named = named.replaceAll(timestamp, "<now>");
    }
  }
  return named;
};

const SESSION_FILE = `config/projects/-repo/${SESSION}.jsonl`;
const file = (lines: ReadonlyArray<unknown>) =>
  lines.map((line) => `${typeof line === "string" ? line : JSON.stringify(line)}\n`).join("");

const fork = async (name: string, [lines, options = {}]: Fork) => {
  const source = file(lines);
  reset({ [SESSION_FILE]: source });
  try {
    const forked = (await runClaudeHistoryOperation(
      "forkSession",
      SESSION,
      JSON.stringify(options),
    )) as { readonly sessionId: string; readonly headMessageId?: string };
    const path = NodePath.join(config, "projects", "-repo", `${forked.sessionId}.jsonl`);
    const copy = NodeFS.readFileSync(path, "utf8");
    const answer = `${JSON.stringify(forked)}\n`;
    const [answered, ...copied] = settled(answer + copy, source, forked.sessionId).split("\n");
    return { name, source, options, answer: answered, copy: copied };
  } catch (error) {
    return { name, source, options, error: (error as Error).message };
  }
};

const said = (type: string, n: number, parent: number | null, extra: Extra = {}) =>
  entry(type, n, parent, { isSidechain: true, agentId: "ag1", ...extra });
const task = (n: number, parent: number | null, extra?: Extra) => said("user", n, parent, extra);
const work = (n: number, parent: number | null, extra?: Extra) =>
  said("assistant", n, parent, extra);
const own = (lines: ReadonlyArray<unknown>, meta?: unknown) => ({
  "agent-ag1.jsonl": file(lines),
  ...(meta === undefined ? {} : { "agent-ag1.meta.json": meta }),
});
const one = () => file([task(1, null)]);

const subagents: Readonly<
  Record<string, () => readonly [files: Files, options?: Readonly<Record<string, unknown>>]>
> = {
  "a conversation": () => [own([task(1, null), work(2, 1), task(3, 2), work(4, 3)])],
  "no file": () => [{}],
  "an empty file": () => [own([])],
  "a call and a parent": () => [
    own([task(1, null), work(2, 1)], { agentType: "x", toolUseId: "toolu_1", parentAgentId: "p" }),
  ],
  "other names of a call": () => [
    own([task(1, null)], { tool_use_id: "a", parentToolUseId: "b", parent_agent_id: "c" }),
  ],
  "a call that is no text": () => [own([task(1, null)], { toolUseId: 3, parentAgentId: "p" })],
  "an empty call": () => [own([task(1, null)], { toolUseId: "", parentAgentId: "" })],
  "a broken note": () => [own([task(1, null)], "{broken")],
  "a limit": () => [own([task(1, null), work(2, 1)], { toolUseId: "t" }), { limit: 1 }],
  "a limit of nothing": () => [own([task(1, null), work(2, 1)]), { limit: 0 }],
  "a limit below nothing": () => [own([task(1, null), work(2, 1)]), { limit: -1 }],
  "the folder of the project": () => [own([task(1, null)]), { dir: "/repo" }],
  "an agent of a workflow": () => [
    {
      "workflows/w/agent-ag1.jsonl": one(),
      "workflows/w/agent-ag1.meta.json": { toolUseId: "w" },
    },
  ],
  "a dot in the name": () => [{ "agent-a.b.jsonl": one() }, { agentId: "a.b" }],
  "a name in another folder": () => [own([task(1, null)]), { agentId: "../agent-ag1" }],
  "no name": () => [own([task(1, null)]), { agentId: "" }],
  "a file between": () => [own([task(1, null), said("attachment", 2, 1), work(3, 2)])],
  "a notice between": () => [own([task(1, null), said("system", 2, 1), work(3, 2)])],
  "progress between": () => [own([task(1, null), said("progress", 2, 1), work(3, 2)])],
  "hidden prompts": () => [
    own([task(1, null, { isMeta: true }), work(2, 1), task(3, 2, { teamName: "t" })]),
  ],
  "a notice last": () => [own([task(1, null), work(2, 1), said("system", 3, 2)])],
  "an older branch goes on": () => [
    own([task(1, null), work(2, 1), task(3, 2), task(4, 2), work(5, 3)]),
  ],
  "a file on another branch last": () => [
    own([task(1, null), work(2, 1), task(3, 2), said("attachment", 4, 2)]),
  ],
  "the same id twice": () => [own([task(1, null), work(2, 1), task(3, 2), work(2, 1)])],
  "a circle": () => [own([task(1, 2), work(2, 1)])],
  "a parent that is gone": () => [own([work(2, 1), task(3, 2)])],
  compacted: () => [
    own([task(1, null), work(2, 1), compacted(3, segment(2, 4, 2)), task(4, 3), work(5, 4)]),
  ],
};

const subagent = async (
  name: string,
  [files, options = {}]: readonly [Files, Readonly<Record<string, unknown>>?],
) => {
  const placed = Object.entries(files).map(([path, contents]) => [
    `config/projects/-repo/${SESSION}/subagents/${path}`,
    contents,
  ]);
  const asked = { agentId: "ag1", ...options };
  reset({ [SESSION_FILE]: file([ask(9, null)]), ...Object.fromEntries(placed) });
  const found = await runClaudeHistoryOperation(
    "getSubagentMessages",
    SESSION,
    JSON.stringify(asked),
  );
  return { name, files: Object.fromEntries(placed), options: asked, messages: found };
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
const recordedForks = [];
for (const [name, made] of Object.entries(forks)) recordedForks.push(await fork(name, made()));
const recordedSubagents = [];
for (const [name, made] of Object.entries(subagents)) {
  recordedSubagents.push(await subagent(name, made()));
}
reset({});
const missing = await read(SESSION, { dir: "/repo" });

NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(
  output,
  `${JSON.stringify(
    {
      session: SESSION,
      settings: recordedSettings,
      sessions: recordedSessions,
      lookups,
      missing,
      forks: recordedForks,
      subagents: recordedSubagents,
    },
    null,
    2,
  )}\n`,
);
console.log(
  `Recorded ${recordedSettings.length} settings, ${recordedSessions.length} sessions, ${lookups.length} lookups, ${recordedForks.length} forks, ${recordedSubagents.length} subagents`,
);
