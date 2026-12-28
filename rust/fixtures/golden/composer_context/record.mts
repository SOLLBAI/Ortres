// Records what `composerContextReferences.test.ts` and `assistantCitations.test.ts` get from
// `projectComposerContextForProvider` and `expandAssistantCitationsForProvider`, and what made-up
// messages get. From a checkout with dependencies installed, run:
//   node rust/fixtures/golden/composer_context/record.mts
import * as fs from "node:fs";
import { registerHooks } from "node:module";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

type Any = any;
const here = path.dirname(fileURLToPath(import.meta.url));
const folder = path.resolve(here, "../../../../packages/shared/src");
const urlOf = (file: string) => pathToFileURL(path.join(folder, file)).href;
const contexts = await import(urlOf("composerContextReferences.ts"));
const citations = await import(urlOf("assistantCitations.ts"));

const lines = new Set<string>();
const record = (call: string, input: Any, answer: string) => {
  const line = JSON.stringify({ call, ...input, answer });
  // A Rust test has the citation of the largest size.
  if (line.length < 30_000) lines.add(line);
  return answer;
};
const project = (input: Any) =>
  record("project", input, contexts.projectComposerContextForProvider(input));
const expand = (text: string) =>
  record("expand", { text }, citations.expandAssistantCitationsForProvider(text));

// The cases assert nothing here: Node's own test run does that.
const nothing: Any = new Proxy(() => undefined, {
  get: () => nothing,
  apply: () => nothing,
});
const it: Any = (_name: string, run: () => void) => run();
it.each = (rows: Any[]) => (_name: string, run: (...row: Any[]) => void) => {
  for (const row of rows) run(...(Array.isArray(row) ? row : [row]));
};
const describe = (_name: string, run: () => void) => run();
const modules: Record<string, Any> = {
  "vite-plus/test": { describe, expect: nothing, it },
  "./composerContextReferences.ts": { ...contexts, projectComposerContextForProvider: project },
  "./assistantCitations.ts": { ...citations, expandAssistantCitationsForProvider: expand },
};
Object.assign(globalThis, { recorder: modules });
const tests = [urlOf("composerContextReferences.test.ts"), urlOf("assistantCitations.test.ts")];
registerHooks({
  resolve(specifier, context, next) {
    const values = modules[specifier];
    if (values === undefined || !tests.includes(context.parentURL ?? "")) {
      return next(specifier, context);
    }
    const source = Object.keys(values)
      .map((key) => `export const ${key} = globalThis.recorder[${JSON.stringify(specifier)}].${key};`)
      .join("\n");
    const url = `data:text/javascript,${encodeURIComponent(source)}`;
    return { url, format: "module", shortCircuit: true };
  },
});
for (const test of tests) await import(test);

let state = 20_261_228;
const random = (below: number) => {
  state = (Math.imul(state, 1_103_515_245) + 12_345) >>> 0;
  return Math.floor((state / 2 ** 32) * below);
};
const pick = <T,>(values: readonly T[]): T => values[random(values.length)]!;
const chance = (percent: number) => random(100) < percent;

const TEXTS = [
  "",
  " ",
  "Plain words",
  "  Two  spaces\tand\r\nlines \n",
  "a\n\n b\n\n",
  "</t3_context> </CONTEXT><Context id=\"x\"> <contexts> <t3_context_x> </ context> <//context>",
  "\u00a0nbsp\ufeffbom\u0085nel\u2028line",
  "quotes \" & < > \\ and ; ] [ `",
  "日本語 🚀 and é",
  "\u0001control\u007f",
];
const textOf = () => pick(TEXTS);
const LABELS = [
  "",
  "Label",
  " spaced \u00a0 out\ufeff ",
  "a;b\\c \u0085 d",
  "<t3_context>",
  "&\"quoted\"",
  "x".repeat(250),
  `${"y".repeat(199)}🚀 cut`,
  "🚀".repeat(256),
  "🚀".repeat(257),
  "z".repeat(513),
];
const element = (): Any => ({
  pageUrl: "http://localhost:3000/a?b=1&c=<d>",
  pageTitle: pick([null, "", "Checkout", " "]),
  tagName: "button",
  selector: pick([null, "", "#pay > b"]),
  htmlPreview: textOf(),
  componentName: pick([null, "", "Pay"]),
  source: pick([
    null,
    { functionName: null, fileName: null, lineNumber: 3, columnNumber: null },
    { functionName: "f", fileName: "", lineNumber: 3, columnNumber: 4 },
    { functionName: null, fileName: "Pay.tsx", lineNumber: null, columnNumber: 4 },
    { functionName: null, fileName: "Pay.tsx", lineNumber: 0, columnNumber: 0 },
    { functionName: null, fileName: "Pay.tsx", lineNumber: 12, columnNumber: null },
  ]),
  styles: textOf(),
});
const citation = (): Any => ({
  version: 1,
  environmentId: pick(["env", "environment/remote", "環境"]),
  threadId: pick(["thread:one", "a b", "100%"]),
  messageId: "assistant?one",
  text: pick(TEXTS.slice(2)),
  ...(chance(40) ? { comment: textOf() } : {}),
  start: random(50),
  end: 50 + random(50),
  prefix: "Before & <b>",
  suffix: pick(["", " After"]),
});
const PAYLOADS = [
  null,
  "text </context>",
  -0,
  [1, 1.5, 1e21, 1e-7, 123456789012345680000],
  { b: { a: "<b>" }, a: [true, null], "10": 1, "2": 2 },
];
const KINDS: Record<string, () => Any> = {
  image: () => ({ name: textOf(), mimeType: "image/png", sizeBytes: 12, attachmentId: "a-1" }),
  file: () => ({ name: "notes.md", mimeType: "text/plain", sizeBytes: 0, attachmentId: "a-2" }),
  terminal: () => ({
    terminalId: "t",
    terminalLabel: textOf(),
    lineStart: random(4),
    lineEnd: random(8),
    text: textOf(),
  }),
  element,
  "preview-annotation": () => {
    const elements = Array.from({ length: random(3) }, element);
    return {
      annotationId: "p",
      pageUrl: "http://localhost:3000/",
      pageTitle: pick([null, " ", " Title "]),
      comment: textOf(),
      targetSummary: pick(["", "2 targets"]),
      styleChanges: pick([[], ["color: red → blue", "font-size: 12px"]]),
      ...(chance(60) ? { elements } : {}),
      ...(chance(40) ? { screenshotContextId: "ctx_shot" } : {}),
    };
  },
  "review-comment": () => ({
    sectionId: "s",
    sectionTitle: textOf(),
    filePath: "src/a.ts",
    startIndex: 1,
    endIndex: 4,
    rangeLabel: "2 to 5",
    text: textOf(),
    diff: textOf(),
    ...(chance(50) ? { fenceLanguage: pick(["ts", ""]) } : {}),
  }),
  mention: () => ({ path: "src/ä <context>.ts" }),
  skill: () => ({ name: "pinchtab" }),
  thread: () => ({ environmentId: "env\"1", threadId: "thread\\1", title: textOf() }),
  environment: () => ({ environmentId: "environment-vps" }),
  response: () => ({
    citation: citation(),
    itemId: "item-\n1",
    ...(chance(50)
      ? {
          subagents: [
            { threadId: "s1", title: textOf() },
            { threadId: "s2", title: "remote", environmentId: "env-2" },
          ],
        }
      : {}),
  }),
  "future-kind": () => ({ payload: pick(PAYLOADS) }),
};
for (let message = 0; message < 400; message += 1) {
  const records: Any[] = Array.from({ length: random(5) }, (_, index) => {
    const kind = pick(Object.keys(KINDS));
    const contextId = chance(12) ? "ctx_0" : `ctx_${index}`;
    return { version: 1, contextId, label: "Stored", kind, ...KINDS[kind]!() };
  });
  const parts = Array.from({ length: random(6) }, () => {
    if (chance(15)) return citations.serializeAssistantCitation(citation());
    if (chance(20)) return textOf();
    const id = random(5);
    const kind = chance(10) ? "file" : (records[id]?.kind ?? "gone-kind");
    return `${pick(["", "!"])}[${pick(LABELS)}](t3-context://v1/${kind}/ctx_${id})`;
  });
  project({ text: parts.join(pick(["", " ", "\n"])), records });
}
const query = "text=quote&start=0&end=5&prefix=&suffix=";
for (const href of [
  `a/b/c?${query}`,
  `a/b/c?${query}&comment=`,
  `a/b/c?${query}&comment=%3Cb%3E&comment=2`,
  `a/b/c?${query}&more=1`,
  `a/b/c?${query}&text=2`,
  `a/b/c?${query}#hash`,
  `a/b?${query}`,
  `a/b/c/d?${query}`,
  `a/./c?${query}`,
  `a/%zz/c?${query}`,
  `a/b%/c?${query}`,
  `a/%ff/c?${query}`,
  `a/%2F/c?${query}`,
  `a/%20/c?${query}`,
  `a/b\ufeff/c?${query}`,
  `a/b\u0085/c?${query}`,
  `a/b/c?text=quote+more%20%zz&start=0&end=5&prefix=&suffix=%F0%9F`,
  `a/b/c?text=quote&start=5&end=5&prefix=&suffix=`,
  `a/b/c?text=quote&start=+0&end=5&prefix=&suffix=`,
  `a/b/c?text=quote&start=٠&end=٥&prefix=&suffix=`,
  `a/b/c?text=quote&start=000&end=0000000000000005&prefix=&suffix=`,
]) {
  expand(`See [Assistant quote](t3-citation://v1/${href}) twice [Assistant quote](t3-citation://v1/${href}).`);
}

const output = [...lines];
fs.writeFileSync(path.join(here, "node.jsonl"), `${output.join("\n")}\n`);
console.log(`${output.length} cases`);
